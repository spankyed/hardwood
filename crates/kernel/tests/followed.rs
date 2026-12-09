//! What a commit wrote of the space, read back by another: one a commit behind reads only that commit's pages of
//! the chain and comes to the space the writer has, one that reads the chain whole comes to the same, one that read
//! it whole and writes on begins the chain again where the writer would, and a chain that is not one is refused.

mod chain;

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
    let mut db = Db::create(Sim::new(), PAGE, WHICH).expect("an empty file takes a database");
    assert!(db.store().file().len() >= 16 * u64::from(PAGE), "a new file has room for the pages");
    for (at, bytes) in pages {
        db.store_mut().file_mut().write(at * u64::from(PAGE), bytes).expect("it is written");
    }
    let hash = Blake3::of(pages.iter().find(|(at, _)| *at == newest).expect("the newest is written").1);
    db.adopt_space(Spill { len, page: PageNumber::new(newest).expect("not zero"), hash, head: false })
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

/// A chain of these pages, oldest first, each naming the one before it, laid from page 3 on, and adopted by a
/// database that has nothing of the space, its newest said to be `len` pages long and named by `hash`, or by its
/// own hash if none.
fn adopted_chain(changes: &[Change<'_>], len: u64, hash: Option<[u8; 16]>) -> Result<(), Error> {
    let mut pages: Vec<(u64, Vec<u8>)> = Vec::new();
    let mut before = None;
    for (at, change) in (3..).zip(changes) {
        let stamp = Seq::new(1, at - 1);
        let (bytes, checksum) = page(stamp, before, change);
        before = Some(Before { page: PageNumber::new(u64::from(at)).expect("not zero"), checksum, stamp });
        pages.push((u64::from(at), bytes));
    }
    let newest = pages.last().expect("a page").0;
    let mut db = Db::create(Sim::new(), PAGE, WHICH).expect("an empty file takes a database");
    for (at, bytes) in &pages {
        db.store_mut().file_mut().write(at * u64::from(PAGE), bytes).expect("it is written");
    }
    let hash = hash.unwrap_or_else(|| Blake3::of(&pages.last().expect("a page").1));
    let page = PageNumber::new(newest).expect("not zero");
    db.adopt_space(Spill { len: len * u64::from(PAGE), page, hash, head: false })
}

/// Two pages, the second saying `then` of what the first said.
fn then(first: Change<'_>, then: Change<'_>) -> Result<(), Error> {
    adopted_chain(&[first, then], 2, None)
}

/// A subtree dropped under commit 1, at `page`.
fn dropped(page: u64) -> (u64, Child, u8) {
    let child = Child {
        page: PageNumber::new(page).expect("not zero"),
        checksum: 0x0102_0304,
        stamp: Seq::new(1, 1),
        interval: Seq::new(1, 1),
        count: 5,
        hash: [7; 16],
    };
    (1, child, 1)
}

#[test]
fn a_page_that_takes_out_what_is_not_in_a_list_or_puts_in_what_is_is_refused() {
    let end = 20;
    let at = |end: u64| Change { end, ..Change::default() };
    // Free: out what is not free, in what is.
    let five = [(5, 1)];
    let seven = [(7, 1)];
    let has_five = Change { free_in: &five, ..at(end) };
    assert_eq!(then(has_five, Change { free_out: &five, ..at(end) }), Ok(()));
    assert_eq!(then(has_five, Change { free_out: &seven, ..at(end) }), REFUSED, "free out, not free");
    assert_eq!(then(has_five, Change { free_in: &seven, ..at(end) }), Ok(()));
    assert_eq!(then(has_five, Change { free_in: &five, ..at(end) }), REFUSED, "free in, free already");
    // Waiting: out what does not wait, in what does.
    let waits = [(1, (5, 1))];
    let other = [(1, (7, 1))];
    let has_waiting = Change { waiting_in: &waits, ..at(end) };
    assert_eq!(then(has_waiting, Change { waiting_out: &waits, ..at(end) }), Ok(()));
    assert_eq!(then(has_waiting, Change { waiting_out: &other, ..at(end) }), REFUSED, "waiting out, not waiting");
    assert_eq!(then(has_waiting, Change { waiting_in: &other, ..at(end) }), Ok(()));
    assert_eq!(then(has_waiting, Change { waiting_in: &waits, ..at(end) }), REFUSED, "waiting in, waiting already");
    // Dropped: out what was not dropped, in what was.
    let twelve = [dropped(12)];
    let thirteen = [dropped(13)];
    let has_dropped = Change { dropped_in: &twelve, ..at(end) };
    assert_eq!(then(has_dropped, Change { dropped_out: &twelve, ..at(end) }), Ok(()));
    assert_eq!(then(has_dropped, Change { dropped_out: &thirteen, ..at(end) }), REFUSED, "dropped out, not dropped");
    assert_eq!(then(has_dropped, Change { dropped_in: &thirteen, ..at(end) }), Ok(()));
    assert_eq!(then(has_dropped, Change { dropped_in: &twelve, ..at(end) }), REFUSED, "dropped in, dropped already");
}

#[test]
fn an_extent_that_waits_past_the_end_the_chain_comes_to_is_refused() {
    // As with what is free: a page says none past its own end, so what reaches it is an older page's, within the end
    // it said, and the end the newest says is short of it.
    let waits = [(1, (12, 3))];
    let older = Change { end: 20, waiting_in: &waits, ..Change::default() };
    assert_eq!(then(older, Change { end: 20, ..Change::default() }), Ok(()));
    assert_eq!(then(older, Change { end: 15, ..Change::default() }), Ok(()));
    assert_eq!(then(older, Change { end: 14, ..Change::default() }), REFUSED, "across the end");
    assert_eq!(then(older, Change { end: 10, ..Change::default() }), REFUSED, "past the end");
}

#[test]
fn a_chain_longer_or_shorter_than_its_commit_says_is_refused() {
    let nothing = Change { end: 10, ..Change::default() };
    assert_eq!(adopted_chain(&[nothing, nothing, nothing], 3, None), Ok(()));
    // Longer: refused where the count runs out, and again where the pages are counted; either alone refuses it.
    assert_eq!(adopted_chain(&[nothing, nothing, nothing], 2, None), REFUSED, "a page more than said");
    assert_eq!(adopted_chain(&[nothing, nothing, nothing], 1, None), REFUSED, "two pages more than said");
    // Shorter: the first page names none before it, and fewer were read than the commit said.
    assert_eq!(adopted_chain(&[nothing, nothing], 3, None), REFUSED, "a page fewer than said");
    assert_eq!(adopted_chain(&[nothing], 4, None), REFUSED, "three pages fewer than said");
}

#[test]
fn a_newest_page_its_commit_does_not_name_is_refused() {
    let nothing = Change { end: 10, ..Change::default() };
    assert_eq!(adopted_chain(&[nothing], 1, None), Ok(()));
    let (other, _) = page(Seq::new(1, 9), None, &nothing);
    assert_eq!(adopted_chain(&[nothing], 1, Some(Blake3::of(&other))), REFUSED, "named by another page's hash");
    assert_eq!(adopted_chain(&[nothing, nothing], 2, Some([0; 16])), REFUSED, "named by no page's hash");
}
