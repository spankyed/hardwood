//! What a commit wrote of the space, read back by another: one a commit behind reads only that commit's pages of
//! the chain and comes to the space the writer has, one that reads the chain whole comes to the same, one that read
//! it whole and writes on begins the chain again where the writer would, and a chain that is not one is refused.

use crate::chain;

use std::collections::BTreeSet;

use hardwood_format::branch::Child;
use hardwood_format::hash::Blake3;
use hardwood_format::leaf::Spill;
use hardwood_format::seq::Seq;
use hardwood_format::space::{self, Before, Change};
use hardwood_format::{Malformed, PageNumber};
use hardwood_kernel::system::File;
use hardwood_kernel::tree::{At, Db, Error};
use hardwood_sim::{Call, Sim};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;

/// Everything a commit says of the space: the end, the free extents, what waits, and what was dropped and not yet
/// read.
type Said = (u64, Vec<(u64, u64)>, Vec<(u64, (u64, u64))>, Vec<(u64, Child, u8)>);

/// What the writer's newest commit says of the space, taken before anything is let go after it: what is leased is
/// free by what a commit says.
fn writers(db: &Db<Sim>) -> Said {
    let mut waiting: Vec<_> = db.space().queued().collect();
    waiting.sort_unstable();
    (db.store().end(), db.space().free_and_out(), waiting, db.dropped().collect())
}

/// What a database that loaded a commit's space has of it.
fn followers(db: &Db<Sim>) -> Said {
    let mut waiting: Vec<_> = db.space().queued().collect();
    waiting.sort_unstable();
    (db.store().end(), db.space().free().collect(), waiting, db.dropped().collect())
}

/// A file of these bytes.
fn file_of(bytes: &[u8]) -> Sim {
    let mut sim = Sim::new();
    sim.grow(bytes.len() as u64).expect("it grows");
    sim.write(0, bytes).expect("it is written");
    sim.forget_log();
    sim
}

/// Have a follower's file be the writer's bytes, as a process that shares the file sees it, with nothing of what
/// that asked kept.
fn share(follower: &mut Db<Sim>, bytes: &[u8]) {
    let file = follower.store_mut().file_mut();
    let len = bytes.len() as u64;
    if file.len() < len {
        file.grow(len).expect("it grows");
    } else if file.len() > len {
        file.cut(len).expect("it is cut");
    }
    file.write(0, bytes).expect("it is written");
    file.forget_log();
    follower.store_mut().measure();
}

/// A commit's work, the same for each `c` whoever does it: puts, values in pages of their own, deletes one at a time
/// and by range, and a tree grown and dropped, so that one commit frees, queues and drops.
fn work(db: &mut Db<Sim>, c: u64) {
    let row = |n: u64| format!("row/{n:06}").into_bytes();
    let base = (c * 397) % 3_000;
    for n in 0..150 + (c * 31) % 300 {
        let len = if (n + c).is_multiple_of(37) { 5_000 } else { 60 + (n * c) % 200 };
        db.put(b"t", &row(base + n), &vec![c as u8; len as usize]).expect("a write is open");
    }
    for n in 0..(c * 13) % 120 {
        db.delete(b"t", &row((base + n * 7) % 3_000)).expect("a write is open");
    }
    match c % 5 {
        0 => (0..1_500).for_each(|n| _ = db.put(b"big", &row(n), &[c as u8; 200]).expect("a write is open")),
        2 => _ = db.drop_tree(b"big").expect("a write is open"),
        3 => {
            let range = (std::ops::Bound::Included(row(base)), std::ops::Bound::Excluded(row(base + 400)));
            _ = db.delete_range(b"t", &range).expect("a write is open");
        }
        _ => {}
    }
}

/// Work that leaves the space in hundreds of extents, more than a page of the chain says: rows, then one of every
/// other leaf's rows deleted, so that every other leaf is written again and the one it was is free. After that, a few
/// rows a commit, so that the chain grows a page at a time.
fn scattered(db: &mut Db<Sim>, c: u64) {
    let row = |n: u64| format!("row/{n:06}").into_bytes();
    match c {
        0 => (0..20_000).for_each(|n| _ = db.put(b"t", &row(n), &[7; 100]).expect("a write is open")),
        1 => (0..20_000).step_by(70).for_each(|n| _ = db.delete(b"t", &row(n)).expect("a write is open")),
        _ => (0..20).for_each(|n| _ = db.put(b"u", &row(c * 20 + n), &[c as u8; 100]).expect("a write is open")),
    }
}

/// The stamps of a commit's chain, newest first.
fn stamps(db: &Db<Sim>) -> Vec<Seq> {
    let spill = db.space_of(At::Newest).expect("it is there").expect("a commit says what the space is");
    chain::pages(db.store().file().bytes(), spill, u64::from(PAGE)).into_iter().map(|(_, stamp)| stamp).collect()
}

/// What is said to have changed: the extents that are no longer free and those that came to be, and what no longer
/// waits and what came to.
type Changed = (BTreeSet<(u64, u64)>, BTreeSet<(u64, u64)>, BTreeSet<(u64, (u64, u64))>, BTreeSet<(u64, (u64, u64))>);

/// What the pages of the newest commit's chain that `seq` wrote say changed, each said once.
fn said_changed(db: &Db<Sim>, seq: Seq) -> Changed {
    let spill = db.space_of(At::Newest).expect("it is there").expect("a commit says what the space is");
    let (bytes, size) = (db.store().file().bytes(), PAGE as usize);
    let mut changed = Changed::default();
    for (at, stamp) in chain::pages(bytes, spill, u64::from(PAGE)) {
        if stamp != seq {
            continue;
        }
        let read = space::read(&bytes[at as usize * size..][..size]).expect("a page of the chain");
        read.free_out().for_each(|extent| assert!(changed.0.insert(extent), "{extent:?} said twice"));
        read.free_in().for_each(|extent| assert!(changed.1.insert(extent), "{extent:?} said twice"));
        read.waiting_out().for_each(|waiting| assert!(changed.2.insert(waiting), "{waiting:?} said twice"));
        read.waiting_in().for_each(|waiting| assert!(changed.3.insert(waiting), "{waiting:?} said twice"));
    }
    changed
}

/// What changed from what one commit said to what the next says, and nothing that did not.
fn changed_between(before: &Said, after: &Said) -> Changed {
    let gone = |one: &[(u64, u64)], other: &[(u64, u64)]| one.iter().filter(|e| !other.contains(e)).copied().collect();
    let left = |one: &[(u64, (u64, u64))], other: &[(u64, (u64, u64))]| {
        one.iter().filter(|e| !other.contains(e)).copied().collect()
    };
    (gone(&before.1, &after.1), gone(&after.1, &before.1), left(&before.2, &after.2), left(&after.2, &before.2))
}

/// The chain is begun again by the commit after one whose pages after its whole are as many as the whole: the
/// whole is the pages of the commit that began it, the oldest.
fn begun_again_as_said(before: &[Seq], after: &[Seq], seq: Seq) -> bool {
    let first = *before.last().expect("a chain has a page");
    let whole = before.iter().filter(|stamp| **stamp == first).count();
    (after.last() == Some(&seq)) == (before.len() - whole >= whole)
}

#[test]
fn a_follower_a_commit_behind_reads_that_commits_pages_and_has_the_writers_space() {
    let mut writer = Db::create(Sim::new(), PAGE, WHICH).expect("an empty file takes a database");
    let mut behind: Option<Db<Sim>> = None;
    let mut held = std::collections::BTreeMap::new();
    let mut before: Option<(Seq, Vec<Seq>)> = None;
    let mut said = Said::default();
    let (mut again, mut on, mut past, mut waited, mut dropped, mut freed) = (0, 0, 0, false, false, false);
    for c in 0..90u64 {
        // Holds let go before a commit, so that what waits is released in the commit that frees and drops.
        if let Some(handle) = held.remove(&c.wrapping_sub(6)) {
            writer.let_go(handle).expect("it is held");
        }
        writer.begin().expect("no write is open");
        work(&mut writer, c);
        writer.commit().expect("it is committed");
        let seq = writer.seq(At::Newest).expect("it is there");
        let spill = writer.space_of(At::Newest).expect("it is there").expect("a commit says what the space is");
        let wanted = writers(&writer);
        waited |= !wanted.2.is_empty();
        dropped |= !wanted.3.is_empty();
        freed |= !wanted.1.is_empty();
        let now = stamps(&writer);
        // Read back a commit behind: only what this commit wrote of the chain, and the page it stops at, unless the
        // chain was begun again, which is read whole.
        let follower =
            behind.get_or_insert_with(|| Db::open(file_of(writer.store().file().bytes())).expect("it opens"));
        share(follower, writer.store().file().bytes());
        assert_eq!(follower.adopt_space(spill), Ok(()), "commit {c}");
        assert_eq!(followers(follower), wanted, "commit {c}: a commit behind");
        let new = now.iter().take_while(|stamp| **stamp == seq).count();
        // A commit's pages say what changed since the commit before, and nothing that did not: an extent that went and
        // came back is not said to have done either. Begun again, they say all of it, as changed from nothing.
        let from = match &before {
            Some((last, _)) if now.contains(last) => said,
            _ => Said::default(),
        };
        assert_eq!(said_changed(&writer, seq), changed_between(&from, &wanted), "commit {c}: what its pages say");
        said = wanted.clone();
        let reads = match &before {
            Some((last, _)) if now.contains(last) => {
                on += 1;
                past += usize::from(now.len() > new + 1);
                new + 1
            }
            Some(_) => {
                again += 1;
                now.len()
            }
            None => now.len(),
        };
        let file = follower.store().file();
        assert_eq!(file.asked(Call::CopyOut).0, reads, "commit {c}: the pages read of a chain of {}", now.len());
        // Read back whole, by one that had nothing of the space.
        let mut whole = Db::open(file_of(writer.store().file().bytes())).expect("it opens");
        assert_eq!(whole.adopt_space(spill), Ok(()), "commit {c}");
        assert_eq!(followers(&whole), wanted, "commit {c}: read whole");
        if c % 3 == 0 {
            held.insert(c, writer.hold());
        }
        before = Some((seq, now));
    }
    assert!(waited && dropped && freed, "something waited, was dropped and was free");
    assert!(again > 0 && on > 0 && past > 0, "begun again {again}, read on {on}, a chain past what was read {past}");
}

#[test]
fn one_that_read_the_chain_whole_and_writes_on_begins_it_again_where_the_writer_does() {
    let mut writer = Db::create(Sim::new(), PAGE, WHICH).expect("an empty file takes a database");
    let mut other: Option<Db<Sim>> = None;
    let mut before = Vec::new();
    let mut again = 0;
    for c in 0..70u64 {
        writer.begin().expect("no write is open");
        let seq = writer.seq(At::Writing).expect("a write is open");
        scattered(&mut writer, c);
        writer.commit().expect("it is committed");
        if let Some(other) = &mut other {
            other.begin_as(seq).expect("no write is open");
            scattered(other, c);
            other.commit().expect("it is committed");
            assert_eq!(stamps(other), stamps(&writer), "commit {c}");
            assert!(begun_again_as_said(&before, &stamps(other), seq), "commit {c}");
            again += usize::from(stamps(other).last() == Some(&seq));
        }
        let now = stamps(&writer);
        if !before.is_empty() {
            assert!(begun_again_as_said(&before, &now, seq), "commit {c}");
        }
        // Once the chain has pages past its whole, and is not yet begun again, another opens the file and reads it
        // whole: what it counts of the whole is all that says when it begins the chain again.
        let first = *now.last().expect("a chain has a page");
        let whole = now.iter().filter(|stamp| **stamp == first).count();
        if other.is_none() && now.len() > whole && now.len() - whole < whole {
            let mut opened = Db::open(file_of(writer.store().file().bytes())).expect("it opens");
            let root = writer.root(At::Newest).expect("it is there").map(|root| (root.child, root.height));
            let space = writer.space_of(At::Newest).expect("it is there");
            assert_eq!(opened.follow(seq, root, space), Ok(()));
            eprintln!("followed: another reads the chain whole at commit {c}: {} pages, the whole {whole}", now.len());
            other = Some(opened);
        }
        before = now;
    }
    assert!(other.is_some() && again > 0, "it wrote on, and began the chain again {again} times");
    eprintln!("followed: one that read the chain whole wrote on and began it again {again} times");
}

/// A page of a chain, and its checksum.
fn page(stamp: Seq, before: Option<Before>, change: &Change<'_>) -> (Vec<u8>, u32) {
    let mut bytes = vec![0; PAGE as usize];
    let checksum = space::write(&mut bytes, stamp, before, change);
    (bytes, checksum)
}

/// What a database that has nothing of the space comes to of a chain whose pages lie at `pages` and whose newest
/// is said to be `len` bytes: pages from 3 on, in a file of 16.
fn adopted(pages: &[(u64, &[u8])], newest: u64, len: u64) -> Result<(), Error> {
    let hash = Blake3::of(pages.iter().find(|(at, _)| *at == newest).expect("the newest is written").1);
    adopted_as(pages, newest, len, hash)
}

/// As [`adopted`], the commit naming its newest page by `hash`.
fn adopted_as(pages: &[(u64, &[u8])], newest: u64, len: u64, hash: [u8; 16]) -> Result<(), Error> {
    adopted_reading(pages, newest, len, hash).0
}

/// As [`adopted_as`], and how many pages of the file were read.
fn adopted_reading(pages: &[(u64, &[u8])], newest: u64, len: u64, hash: [u8; 16]) -> (Result<(), Error>, usize) {
    let mut db = Db::create(Sim::new(), PAGE, WHICH).expect("an empty file takes a database");
    assert!(db.store().file().len() >= 16 * u64::from(PAGE), "a new file has room for the pages");
    for (at, bytes) in pages {
        db.store_mut().file_mut().write(at * u64::from(PAGE), bytes).expect("it is written");
    }
    let before = db.store().file().asked(Call::CopyOut).0;
    let adopted = db.adopt_space(Spill { len, page: PageNumber::new(newest).expect("not zero"), hash, head: false });
    (adopted, db.store().file().asked(Call::CopyOut).0 - before)
}

/// A chain of a page for each change, the oldest first, at pages from 3 on: each names the one before it, and the
/// commit says it is `pages` pages long.
fn chained(changes: &[Change<'_>], pages: u64) -> Result<(), Error> {
    chained_reading(changes, pages).0
}

/// As [`chained`], and how many pages of the file were read.
fn chained_reading(changes: &[Change<'_>], pages: u64) -> (Result<(), Error>, usize) {
    let mut written: Vec<(u64, Vec<u8>)> = Vec::new();
    let mut before = None;
    for (n, change) in changes.iter().enumerate() {
        let (at, stamp) = (3 + n as u64, Seq::new(1, 2 + n as u32));
        let (bytes, checksum) = page(stamp, before, change);
        before = Some(Before { page: PageNumber::new(at).expect("not zero"), checksum, stamp });
        written.push((at, bytes));
    }
    let pages_at: Vec<(u64, &[u8])> = written.iter().map(|(at, bytes)| (*at, bytes.as_slice())).collect();
    let newest = 2 + changes.len() as u64;
    let hash = Blake3::of(&written.last().expect("a chain has a page").1);
    adopted_reading(&pages_at, newest, pages * u64::from(PAGE), hash)
}

/// A subtree dropped, as a chain page says it: its root at `page`.
fn dropped_at(page: u64) -> (u64, Child, u8) {
    let stamp = Seq::new(1, 1);
    let root = Child {
        page: PageNumber::new(page).expect("not zero"),
        checksum: 1,
        stamp,
        interval: stamp,
        count: 0,
        hash: [0; 16],
    };
    (1, root, 1)
}

/// A chain of one page that says these extents are free, of a file of ten pages.
fn free(free: &[(u64, u64)]) -> Result<(), Error> {
    let (bytes, _) = page(Seq::new(1, 2), None, &Change { end: 10, free_in: free, ..Change::default() });
    adopted(&[(3, &bytes)], 3, u64::from(PAGE))
}

/// A chain of two pages that say these extents came to be free, the older, of a file of `end` pages, and then the
/// newer, of ten.
fn free_in_two((end, older): (u64, &[(u64, u64)]), newer: &[(u64, u64)]) -> Result<(), Error> {
    let (first, checksum) = page(Seq::new(1, 2), None, &Change { end, free_in: older, ..Change::default() });
    let before = Before { page: PageNumber::new(3).expect("not zero"), checksum, stamp: Seq::new(1, 2) };
    let (second, _) = page(Seq::new(1, 3), Some(before), &Change { end: 10, free_in: newer, ..Change::default() });
    adopted(&[(3, &first), (4, &second)], 4, 2 * u64::from(PAGE))
}

const REFUSED: Result<(), Error> = Err(Error::NotTheTree(Malformed::Reserved));

#[test]
fn a_free_extent_outside_the_file_or_touching_another_is_refused() {
    // A page says no extent at the header's page, or past its own end: the format writes none and reads none. What
    // reaches the chain is an extent an older page said, within the end it said, past the end the chain comes to.
    assert_eq!(free(&[(5, 5)]), Ok(()));
    assert_eq!(free_in_two((20, &[(5, 3)]), &[]), Ok(()));
    assert_eq!(free_in_two((20, &[(12, 3)]), &[]), REFUSED, "past the end the chain comes to");
    assert_eq!(free_in_two((20, &[(8, 3)]), &[]), REFUSED, "across the end the chain comes to");
    // Two that touch are one extent, said as two: in one page, or one in each.
    assert_eq!(free(&[(3, 1), (5, 1)]), Ok(()));
    assert_eq!(free(&[(3, 1), (4, 1)]), REFUSED, "touching");
    assert_eq!(free(&[(2, 2), (4, 3)]), REFUSED, "touching");
    assert_eq!(free_in_two((10, &[(5, 1)]), &[(7, 1)]), Ok(()));
    assert_eq!(free_in_two((10, &[(5, 1)]), &[(6, 1)]), REFUSED, "touching, in two pages");
    assert_eq!(free_in_two((10, &[(8, 2)]), &[(5, 3)]), REFUSED, "touching, the later first");
}

/// Each page of a chain changes what the pages before it come to: it takes out only what is there and puts in only what
/// is not, and the chain comes to what a commit's space is, with nothing waiting past its end.
#[test]
fn a_page_that_takes_out_what_is_not_there_or_puts_in_what_is_is_refused() {
    let at = |end: u64| Change { end, ..Change::default() };
    let free = [(5, 1)];
    let waiting = [(2, (5, 1))];
    let dropped = [dropped_at(7)];
    let (free_in, free_out) = (Change { free_in: &free, ..at(10) }, Change { free_out: &free, ..at(10) });
    assert_eq!(chained(&[free_in, free_out], 2), Ok(()));
    assert_eq!(chained(&[free_out], 1), REFUSED, "free no longer, and not free");
    assert_eq!(chained(&[free_in, free_in], 2), REFUSED, "free, and free already");
    let (waits, waits_no_longer) =
        (Change { waiting_in: &waiting, ..at(10) }, Change { waiting_out: &waiting, ..at(10) });
    assert_eq!(chained(&[waits, waits_no_longer], 2), Ok(()));
    assert_eq!(chained(&[waits_no_longer], 1), REFUSED, "waiting no longer, and not waiting");
    assert_eq!(chained(&[waits, waits], 2), REFUSED, "waiting, and waiting already");
    let (drops, read) = (Change { dropped_in: &dropped, ..at(10) }, Change { dropped_out: &dropped, ..at(10) });
    assert_eq!(chained(&[drops, read], 2), Ok(()));
    assert_eq!(chained(&[read], 1), REFUSED, "dropped no longer, and not dropped");
    assert_eq!(chained(&[drops, drops], 2), REFUSED, "dropped, and dropped already");
    // What waits within the end an older page said, past the end the chain comes to.
    let far = [(2, (12, 3))];
    assert_eq!(chained(&[Change { waiting_in: &far, ..at(20) }, at(20)], 2), Ok(()));
    assert_eq!(chained(&[Change { waiting_in: &far, ..at(20) }, at(10)], 2), REFUSED, "waiting past the end");
}

/// A chain is as long as its commit says, and its newest page is the one the commit's hash names.
#[test]
fn a_chain_not_as_long_as_its_commit_says_or_not_the_one_it_names_is_refused() {
    let nothing = Change { end: 10, ..Change::default() };
    assert_eq!(chained(&[nothing, nothing], 2), Ok(()));
    assert_eq!(chained(&[nothing, nothing], 1), REFUSED, "longer than its commit says");
    // Refused as soon as it is read past what its commit says, not once it is read to its end.
    assert_eq!(chained_reading(&[nothing; 4], 4), (Ok(()), 4));
    assert_eq!(chained_reading(&[nothing; 4], 1), (REFUSED, 1), "read no further than its commit says");
    assert_eq!(chained(&[nothing], 2), REFUSED, "shorter than its commit says");
    let (bytes, _) = page(Seq::new(1, 2), None, &nothing);
    assert_eq!(adopted_as(&[(3, &bytes)], 3, u64::from(PAGE), Blake3::of(&bytes)), Ok(()));
    let mut other = bytes.clone();
    other[PAGE as usize - 1] ^= 1;
    assert_eq!(adopted_as(&[(3, &bytes)], 3, u64::from(PAGE), Blake3::of(&other)), REFUSED, "not the page named");
}

#[test]
fn a_page_before_that_is_not_the_one_named_is_refused() {
    let nothing = Change { end: 10, ..Change::default() };
    let (older, checksum) = page(Seq::new(1, 2), None, &nothing);
    let named = |checksum: u32, stamp: Seq| {
        let before = Before { page: PageNumber::new(3).expect("not zero"), checksum, stamp };
        page(Seq::new(1, 3), Some(before), &nothing).0
    };
    let chain = |newer: &[u8]| adopted(&[(3, &older), (4, newer)], 4, 2 * u64::from(PAGE));
    assert_eq!(chain(&named(checksum, Seq::new(1, 2))), Ok(()));
    assert_eq!(chain(&named(checksum, Seq::new(1, 1))), REFUSED, "its stamp is not the one named");
    assert_eq!(chain(&named(checksum ^ 1, Seq::new(1, 2))), REFUSED, "its checksum is not the one named");
}

#[test]
fn a_chain_said_in_no_pages_or_in_part_of_one_is_refused() {
    let (bytes, _) = page(Seq::new(1, 2), None, &Change { end: 10, ..Change::default() });
    let size = u64::from(PAGE);
    assert_eq!(adopted(&[(3, &bytes)], 3, size), Ok(()));
    // Of no pages, refused as soon as it is read: a chain has a page. Not a number of pages, its pages would be counted
    // short and the chain taken for as many as it has.
    assert_eq!(adopted(&[(3, &bytes)], 3, 0), REFUSED, "no pages");
    assert_eq!(adopted(&[(3, &bytes)], 3, size + 1), REFUSED, "a page and a byte");
    assert_eq!(adopted(&[(3, &bytes)], 3, 2 * size - 1), REFUSED, "a byte short of two pages");
}

/// A writer's store meets the end of the file only where a commit names a page past it, as a file cut short under
/// the lock leaves: a chain whose newest page lies past the end of the file, or a tree's page within the end a chain
/// says and past the file's. Each is given out to be read, and the read is the system's refusal, not damage: the
/// writer's store is not poisoned, and the space is as it was. Only a reading store answers a page cut off as damage.
#[test]
fn a_page_a_commit_names_past_the_file_is_the_systems_refusal_to_a_writer_and_poisons_nothing() {
    fn past_the_file<T>(refused: &Result<T, Error>) -> bool {
        matches!(
            refused,
            Err(Error::Store(hardwood_kernel::store::Error::System(hardwood_kernel::system::Fault::PastTheEnd { .. })))
        )
    }
    let mut db = Db::create(Sim::new(), PAGE, WHICH).expect("an empty file takes a database");
    let pages = db.store().file().len() / u64::from(PAGE);
    // A chain of one page, at page 3, that says pages are given out twenty past the end of the file.
    let (bytes, _) = page(Seq::new(1, 2), None, &Change { end: pages + 20, ..Change::default() });
    db.store_mut().file_mut().write(3 * u64::from(PAGE), &bytes).expect("it is written");
    let at = |page: u64| Spill {
        len: u64::from(PAGE),
        page: PageNumber::new(page).expect("not zero"),
        hash: Blake3::of(&bytes),
        head: false,
    };
    // Its newest page past the file.
    let (end, space) = (db.store().end(), followers(&db));
    let refused = db.adopt_space(at(pages + 5));
    assert!(past_the_file(&refused), "{refused:?}");
    assert!(!db.store().is_poisoned(), "the writer's store is not poisoned");
    assert_eq!((db.store().end(), followers(&db)), (end, space), "the space is as it was");
    // A catalog's root within the end the chain says, and past the file's.
    let seq = Seq::new(1, 2);
    let root = Child {
        page: PageNumber::new(pages + 5).expect("not zero"),
        checksum: 1,
        stamp: seq,
        interval: seq,
        count: 0,
        hash: [0; 16],
    };
    assert_eq!(db.follow(seq, Some((root, 1)), Some(at(3))), Ok(()));
    assert_eq!(db.store().end(), pages + 20);
    let refused = db.get(At::Newest, b"t", b"k").map(|value| value.is_some());
    assert!(past_the_file(&refused), "{refused:?}");
    assert!(!db.store().is_poisoned(), "the writer's store is not poisoned");
}

/// A follower that read a commit stops reading a chain back only at the very page it has, by page, checksum and stamp
/// together, and never at another page of that commit's stamp. A commit written in two pages, read; then a chain where
/// its newer page is another with its stamp, other extents and a right checksum of its own, as a commit numbered again
/// after a recovery leaves: the follower reads that chain whole, as one that has nothing does, and comes to what it
/// says. Stopped at the page of the same stamp, it would apply only what is after it to what it had, and keep extents
/// the chain no longer says.
#[test]
fn a_follower_stops_only_at_the_page_it_has_and_not_at_another_of_its_stamp() {
    let at = |page: u64, checksum: u32, stamp: Seq| Before {
        page: PageNumber::new(page).expect("not zero"),
        checksum,
        stamp,
    };
    let (n, after) = (Seq::new(1, 2), Seq::new(1, 3));
    let change = |free: &'static [(u64, u64)]| Change { end: 12, free_in: free, ..Change::default() };
    // Commit n, in two pages: 3, then 4.
    let (first, first_sum) = page(n, None, &change(&[(5, 1)]));
    let (had, _) = page(n, Some(at(3, first_sum, n)), &change(&[(7, 1)]));
    // Its newer page made again at 5, and the commit after it at 6.
    let (again, again_sum) = page(n, Some(at(3, first_sum, n)), &change(&[(9, 1)]));
    let (next, _) = page(after, Some(at(5, again_sum, n)), &change(&[(2, 1)]));
    let size = u64::from(PAGE);
    let spill = |newest: u64, pages: u64, bytes: &[u8]| Spill {
        len: pages * size,
        page: PageNumber::new(newest).expect("not zero"),
        hash: Blake3::of(bytes),
        head: false,
    };
    let mut follower = Db::create(Sim::new(), PAGE, WHICH).expect("an empty file takes a database");
    for (page, bytes) in [(3, &first), (4, &had), (5, &again), (6, &next)] {
        follower.store_mut().file_mut().write(page * size, bytes).expect("it is written");
    }
    follower.adopt_space(spill(4, 2, &had)).expect("commit n's chain");
    assert_eq!(followers(&follower).1, vec![(5, 1), (7, 1)]);
    let before = follower.store().file().asked(Call::CopyOut).0;
    follower.adopt_space(spill(6, 3, &next)).expect("the chain after it");
    assert_eq!(follower.store().file().asked(Call::CopyOut).0 - before, 3, "the chain is read whole");
    assert_eq!(followers(&follower).1, vec![(2, 1), (5, 1), (9, 1)], "what the chain says, and not what was had");
}

/// A writer commits n and a follower reads its space; a recovery goes back past n, and commit n is made again with
/// other work, as a commit that was not yet durable is. The follower reads the new chain back whole, by its pages, and
/// has the new writer's space: the newest page of the new n has n's stamp and is not the page it has, so it does not
/// stop there. Stopped at the first page of n's stamp, it would read nothing and keep the space of the n that is gone.
#[test]
fn a_follower_of_a_commit_a_recovery_went_back_past_reads_the_chain_of_the_one_made_again_whole() {
    let mut writer = Db::create(Sim::new(), PAGE, WHICH).expect("an empty file takes a database");
    for c in 0..3 {
        writer.begin().expect("no write is open");
        work(&mut writer, c);
        writer.commit().expect("it is committed");
    }
    // The file as the commit before n left it, which a recovery goes back to.
    let back = writer.store().file().bytes().to_vec();
    let seq = writer.seq(At::Newest).expect("it is there");
    let root = writer.root(At::Newest).expect("it is there").map(|root| (root.child, root.height));
    let space = writer.space_of(At::Newest).expect("it is there");
    writer.begin().expect("no write is open");
    let n = writer.seq(At::Writing).expect("a write is open");
    work(&mut writer, 3);
    writer.commit().expect("it is committed");
    let mut follower = Db::open(file_of(writer.store().file().bytes())).expect("it opens");
    let had = writer.space_of(At::Newest).expect("it is there").expect("a commit says what the space is");
    assert_eq!(follower.adopt_space(had), Ok(()));
    assert_eq!(followers(&follower), writers(&writer), "the follower has n");
    // Gone back past n, n is made again, with other work.
    let mut again = Db::open(file_of(&back)).expect("it opens");
    again.follow(seq, root, space).expect("it follows");
    again.begin_as(n).expect("no write is open");
    work(&mut again, 7);
    again.commit().expect("it is committed");
    assert_eq!(again.seq(At::Newest), Ok(n), "made again as n");
    assert_ne!(writers(&again), writers(&writer), "the n made again says another space");
    let spill = again.space_of(At::Newest).expect("it is there").expect("a commit says what the space is");
    share(&mut follower, again.store().file().bytes());
    assert_eq!(follower.adopt_space(spill), Ok(()));
    assert_eq!(follower.store().file().asked(Call::CopyOut).0, stamps(&again).len(), "the new chain is read whole");
    assert_eq!(followers(&follower), writers(&again), "the follower has the n made again");
}

/// The pages of a commit's chain are found in a few rounds of the 64 it is given, however many pages its change takes:
/// a round takes the pages the change needs, and those change what is free by an extent each at most, a few bytes of
/// a page of the chain. A tree in thousands of leaves, then a row deleted from every other leaf, so that each leaf
/// written again leaves its old page waiting between two in use: thousands of extents, said in tens of pages. Every
/// commit takes two rounds at least: one takes its pages, and the next finds them enough.
#[test]
fn a_change_said_in_many_pages_of_the_chain_finds_its_pages_in_a_few_rounds() {
    let mut db = Db::create(Sim::new(), PAGE, WHICH).expect("an empty file takes a database");
    let row = |n: u64| format!("row/{n:07}").into_bytes();
    db.begin().expect("no write is open");
    (0..200_000).for_each(|n| _ = db.put(b"t", &row(n), &[7; 100]).expect("a write is open"));
    db.commit().expect("it is committed");
    db.begin().expect("no write is open");
    let seq = db.seq(At::Writing).expect("a write is open");
    (0..200_000).step_by(70).for_each(|n| _ = db.delete(b"t", &row(n)).expect("a write is open"));
    db.commit().expect("it is committed");
    let pages = stamps(&db).iter().filter(|stamp| **stamp == seq).count();
    let waiting = db.space().queued().count();
    eprintln!(
        "followed: a change of {waiting} waiting extents, in {pages} pages of the chain, found in {} rounds",
        db.rounds()
    );
    assert!(waiting > 2_000 && pages > 10, "{waiting} waiting extents in {pages} pages");
    // Found in two, and in three at most: the 64 a commit is given leave a margin of twenty times.
    assert!((2..=3).contains(&db.rounds()), "{} rounds", db.rounds());
}

/// A database that adopted a chain of one page saying `first`, and then follows pages saying `then`, the oldest first,
/// each naming the one before, in a commit said to be `pages` pages of chain: whether it was refused, how many pages
/// it read, and how many extents following looked at. Having the first page's commit, it stops at it (W7).
fn followed_after(first: &Change<'_>, then: &[Change<'_>], pages: u64) -> (Result<(), Error>, usize, u64) {
    let (adopted, read, looked, _) = followed_after_doing(first, |_| {}, then, pages);
    (adopted, read, looked)
}

/// Of a follow refused, what it answered and how many pages it read: what it looked at before it found what it
/// refused is not a cost a commit has.
fn refused_after((adopted, read, _): (Result<(), Error>, usize, u64)) -> (Result<(), Error>, usize) {
    (adopted, read)
}

/// As [`followed_after`], with `between` done to the database after it adopted the first page and before it follows:
/// and the database.
fn followed_after_doing(
    first: &Change<'_>,
    between: impl FnOnce(&mut Db<Sim>),
    then: &[Change<'_>],
    pages: u64,
) -> (Result<(), Error>, usize, u64, Db<Sim>) {
    let mut db = Db::create(Sim::new(), PAGE, WHICH).expect("an empty file takes a database");
    let spill = |at: u64, len: u64, bytes: &[u8]| Spill {
        len: len * u64::from(PAGE),
        page: PageNumber::new(at).expect("not zero"),
        hash: Blake3::of(bytes),
        head: false,
    };
    let (one, checksum) = page(Seq::new(1, 2), None, first);
    db.store_mut().file_mut().write(3 * u64::from(PAGE), &one).expect("it is written");
    assert_eq!(db.adopt_space(spill(3, 1, &one)), Ok(()), "the first page is adopted");
    let mut before = Before { page: PageNumber::new(3).expect("not zero"), checksum, stamp: Seq::new(1, 2) };
    let mut newest = one;
    for (n, change) in then.iter().enumerate() {
        let (at, stamp) = (4 + n as u64, Seq::new(1, 3 + n as u32));
        let (bytes, checksum) = page(stamp, Some(before), change);
        db.store_mut().file_mut().write(at * u64::from(PAGE), &bytes).expect("it is written");
        before = Before { page: PageNumber::new(at).expect("not zero"), checksum, stamp };
        newest = bytes;
    }
    between(&mut db);
    let (read, looked) = (db.store().file().asked(Call::CopyOut).0, db.costs().extents_looked_at);
    let adopted = db.adopt_space(spill(3 + then.len() as u64, pages, &newest));
    let (read, looked) = (db.store().file().asked(Call::CopyOut).0 - read, db.costs().extents_looked_at - looked);
    (adopted, read, looked, db)
}

/// What a follower changed of its space since its commit said it, a release of what waited, is set aside: what the
/// next commit's pages say is held to the space as that commit said it, and done to it.
#[test]
fn a_follower_holds_the_next_commit_to_the_space_as_its_own_said_it_whatever_it_changed_since() {
    let first = Change { end: 10, free_in: &[(5, 1), (8, 1)], waiting_in: &[(0, (6, 1))], ..Change::default() };
    let at_ten = Change { end: 10, ..Change::default() };
    // A release joins what waited at (6, 1) to (5, 1), as (5, 2), which no commit has said: what waits under commit 0
    // is before every commit a database made with nothing holds.
    let released = |db: &mut Db<Sim>| {
        let handle = db.hold();
        db.let_go(handle).expect("it is held");
        let free: Vec<_> = db.space().told().collect();
        assert_eq!(free, [(5, 2), (8, 1)], "what waited is released");
    };
    let followed = |then: Change<'_>| {
        let (adopted, _, _, db) = followed_after_doing(&first, released, &[then], 2);
        (adopted, db.space().told().collect::<Vec<_>>(), db.space().queued().collect::<Vec<_>>())
    };
    // (5, 1) was free as the commit said it, and goes: what the release did is undone with it.
    assert_eq!(followed(Change { free_out: &[(5, 1)], ..at_ten }), (Ok(()), vec![(8, 1)], vec![(0, (6, 1))]));
    // (7, 2) touches nothing as the commit said it, though it touches (5, 2), which the release made.
    let after = followed(Change { free_out: &[(8, 1)], free_in: &[(7, 2)], ..at_ten });
    assert_eq!(after, (Ok(()), vec![(5, 1), (7, 2)], vec![(0, (6, 1))]));
    // (6, 1) touches (5, 1), which the release joined into (5, 2).
    assert_eq!(followed(Change { free_in: &[(3, 2)], ..at_ten }).0, REFUSED, "(3, 2) touches (5, 1)");
    assert_eq!(followed(Change { free_in: &[(5, 2)], ..at_ten }).0, REFUSED, "(5, 2) begins where (5, 1) does");
    assert_eq!(followed(Change { free_in: &[(6, 1)], ..at_ten }).0, REFUSED, "(6, 1) touches (5, 1)");
    // (7, 1) touches (8, 1); and what waited as the commit said it stops waiting, though the release took it.
    assert_eq!(followed(Change { free_in: &[(7, 1)], ..at_ten }).0, REFUSED, "(7, 1) touches (8, 1)");
    assert_eq!(
        followed(Change { waiting_out: &[(0, (6, 1))], free_out: &[(8, 1)], free_in: &[(3, 1)], ..at_ten }).0,
        Ok(())
    );
}

/// What is leased of an extent that a followed commit says came to be free is held out, and given to nothing.
#[test]
fn what_is_leased_of_what_a_followed_commit_freed_is_held_out() {
    let first = Change { end: 10, free_in: &[(5, 1), (8, 1)], ..Change::default() };
    let leased = |db: &mut Db<Sim>| db.hold_out(&[(2, 2)]).expect("it is held out");
    let then = Change { end: 10, free_in: &[(1, 3)], ..Change::default() };
    let (adopted, _, looked, db) = followed_after_doing(&first, leased, &[then], 2);
    assert_eq!(adopted, Ok(()));
    // Written before it was read: whether (1, 3) was free and the one after it, three with the check that none other
    // begins where it does; doing it, it and what it joins, three; the lease, and what is free under it, two.
    assert_eq!(looked, 8, "what changed, its neighbours, and the lease");
    assert_eq!(db.space().told().collect::<Vec<_>>(), [(1, 3), (5, 1), (8, 1)], "free as a commit says it");
    assert_eq!(db.space().free().collect::<Vec<_>>(), [(1, 1), (5, 1), (8, 1)], "and given out, the lease held out");
    // What a followed commit says stopped being free, held out by a lease, is no longer held out.
    let leased = |db: &mut Db<Sim>| db.hold_out(&[(5, 1)]).expect("it is held out");
    let taken = Change { end: 10, free_out: &[(5, 1)], ..Change::default() };
    let (adopted, _, looked, db) = followed_after_doing(&first, leased, &[taken], 2);
    assert_eq!(adopted, Ok(()));
    assert_eq!(db.space().told().collect::<Vec<_>>(), [(8, 1)], "free as a commit says it");
    assert_eq!(db.space().free().collect::<Vec<_>>(), [(8, 1)], "and given out");
    // Written before it was read: whether (5, 1) was free, it, and the one held out, with nothing free under it.
    assert_eq!(looked, 3, "what changed, and what is held out");
}

/// What a follower that has a commit's space does to it with the next commit's pages, and each thing it refuses,
/// reached by pages made to be refused for that alone: it reads the new pages and the one it stops at.
#[test]
fn a_follower_that_stops_at_its_own_commit_does_what_the_pages_after_say_and_refuses_what_is_not_so() {
    let first = Change { end: 10, free_in: &[(5, 1), (8, 1)], waiting_in: &[(1, (6, 1))], ..Change::default() };
    let then = |change: Change<'_>| followed_after(&first, &[change], 2);
    let at_ten = Change { end: 10, ..Change::default() };
    // Done: what waited at (6, 1) released, joined to (5, 1) as (5, 2).
    let done = Change { free_out: &[(5, 1)], free_in: &[(5, 2)], waiting_out: &[(1, (6, 1))], ..at_ten };
    // Looked at, written before it was read: in following, whether each was so, one each, and the extent that came
    // to be's neighbour on either side, the one before it being the one that went and so passed, two; in doing it,
    // the one that went and its free part, two, the entry, one, and the one that came and what it joins, three.
    assert_eq!(then(done), (Ok(()), 2, 11), "an extent out, one in, an entry out");
    // The end falls, and everything is within it: every extent as said is looked at, two free and one waiting.
    assert_eq!(then(Change { end: 9, ..Change::default() }), (Ok(()), 2, 3));
    // An extent that comes and goes again over two pages is no change: whether it was free, looked at once.
    let (came, went) = (Change { free_in: &[(2, 1)], ..at_ten }, Change { free_out: &[(2, 1)], ..at_ten });
    assert_eq!(followed_after(&first, &[came, went], 3), (Ok(()), 3, 1));
    let refused = [
        ("what is not free goes", Change { free_out: &[(5, 2)], ..at_ten }),
        ("what is free comes", Change { free_in: &[(8, 1)], ..at_ten }),
        ("what does not wait stops", Change { waiting_out: &[(1, (7, 1))], ..at_ten }),
        ("what waits comes to", Change { waiting_in: &[(1, (6, 1))], ..at_ten }),
        ("touching one before", Change { free_in: &[(9, 1)], ..at_ten }),
        ("touching one after", Change { free_in: &[(3, 2)], ..at_ten }),
        ("over one after", Change { free_in: &[(4, 2)], ..at_ten }),
        ("where another begins", Change { free_in: &[(5, 2)], ..at_ten }),
        ("touching one that came", Change { free_in: &[(2, 1), (3, 1)], ..at_ten }),
        ("the end falls under what is free", Change { end: 8, ..Change::default() }),
    ];
    for (what, change) in refused {
        assert_eq!(refused_after(then(change)), (REFUSED, 2), "{what}");
    }
    // The end falls under what waits, what was free having gone first.
    let (gone, fallen) = (Change { free_out: &[(8, 1)], ..at_ten }, Change { end: 6, free_out: &[(5, 1)], ..at_ten });
    assert_eq!(
        refused_after(followed_after(&first, &[gone, fallen], 3)),
        (REFUSED, 3),
        "the end falls under what waits"
    );
    // Where one an earlier page put in begins.
    let (one, other) = (Change { free_in: &[(2, 1)], ..at_ten }, Change { free_in: &[(2, 2)], ..at_ten });
    assert_eq!(refused_after(followed_after(&first, &[one, other], 3)), (REFUSED, 3), "where one that came begins");
    // What a page put in, a later page's end leaves out.
    let at_twelve = Change { end: 12, ..Change::default() };
    let refused_by_a_later_end = [
        ("free", Change { free_in: &[(10, 2)], ..at_twelve }),
        ("waiting", Change { waiting_in: &[(2, (10, 2))], ..at_twelve }),
    ];
    for (what, change) in refused_by_a_later_end {
        assert_eq!(
            refused_after(followed_after(&first, &[change, at_ten], 3)),
            (REFUSED, 3),
            "{what} past a later end"
        );
    }
    // A commit whose chain is not as long as its pages and the follower's come to.
    assert_eq!(followed_after(&first, &[at_ten], 3).0, REFUSED, "a chain longer than its pages");
}

/// A writer's commits that leave about `extents` free extents, and then a follower a commit behind that follows one
/// commit of a row: how many extents following that commit looked at, how many that commit's pages say changed, and
/// how many are free.
fn following_one_commit(extents: u64) -> (u64, usize, usize) {
    let row = |n: u64| format!("row/{n:07}").into_bytes();
    let mut writer = Db::create(Sim::new(), PAGE, WHICH).expect("an empty file takes a database");
    let mut follower: Option<Db<Sim>> = None;
    let (mut looked, mut changed, mut chain) = (0, 0, 0);
    // Four rows of 900 bytes a leaf: a row deleted from every other leaf frees every other leaf's page, once what
    // waits is released.
    let leaves = 2 * extents;
    // The last commit is a steady one: the chain begun again by the release of every other leaf, and what that
    // queued released, are commits before it.
    for c in 0..6u64 {
        writer.begin().expect("no write is open");
        match c {
            0 => (0..leaves * 4).for_each(|n| _ = writer.put(b"t", &row(n), &[7; 900]).expect("a write is open")),
            1 => (0..leaves).step_by(2).for_each(|leaf| _ = writer.delete(b"t", &row(leaf * 4)).expect("open")),
            _ => _ = writer.put(b"u", &row(c), &[c as u8; 100]).expect("a write is open"),
        }
        writer.commit().expect("it is committed");
        let spill = writer.space_of(At::Newest).expect("it is there").expect("a commit says what the space is");
        let follower =
            follower.get_or_insert_with(|| Db::open(file_of(writer.store().file().bytes())).expect("it opens"));
        share(follower, writer.store().file().bytes());
        let before = follower.costs().extents_looked_at;
        assert_eq!(follower.adopt_space(spill), Ok(()), "commit {c}");
        // Taken before the check below, which reads the follower's space whole.
        looked = follower.costs().extents_looked_at - before;
        assert_eq!(followers(follower), writers(&writer), "commit {c}");
        let seq = writer.seq(At::Newest).expect("it is there");
        let said = said_changed(&writer, seq);
        changed = said.0.len() + said.1.len() + said.2.len() + said.3.len();
        // Each commit that adds a page or more to the chain, and does not begin it again, is followed by what it
        // changed: as the steady commit is, so is the one that releases what the chain begun again left waiting, all
        // of it under one commit.
        let now = stamps(&writer).len();
        if now > chain {
            assert!(looked <= 8 * changed as u64 + 16, "commit {c}: {looked} looked at, of {changed} changed");
        }
        chain = now;
        eprintln!(
            "followed: {extents}: commit {c}: out {} in {} waiting out {} in {}, looked {looked}, chain {:?}",
            said.0.len(),
            said.1.len(),
            said.2.len(),
            said.3.len(),
            stamps(&writer).len()
        );
    }
    (looked, changed, writer.space().free().count())
}

/// A follower a commit behind looks at what that commit changed of the space, and not at what is free: a few extents
/// for each the commit's pages say changed, in a file with a hundred free and in one with ten thousand (W7,
/// `cost.run-by-what-it-changed` over two processes). Counted by the space's own look, as a commit's are.
#[test]
fn a_follower_a_commit_behind_looks_at_what_the_commit_changed_however_many_are_free() {
    let (few, few_changed, few_free) = following_one_commit(100);
    let (many, many_changed, many_free) = following_one_commit(10_000);
    eprintln!("followed: {few} extents looked at with {few_free} free, {many} with {many_free}");
    assert!(few_free >= 90 && many_free >= 9_000, "{few_free} and {many_free} free");
    // Written before it was read: at most eight for each extent changed and sixteen more, and under 64 in both. Each
    // extent changed is looked at once whether it was so, and done with its neighbours, its free parts and what waits
    // beside it; nothing it looks at grows with what is free.
    let bound = |changed: usize| 8 * changed as u64 + 16;
    assert!(
        few <= bound(few_changed) && many <= bound(many_changed),
        "{few} of {few_changed}, {many} of {many_changed}"
    );
    assert!(few < 64 && many < 64, "{few} and {many}");
}
