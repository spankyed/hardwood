//! What a commit says of the file's space: a writer that loads it has the space the commit left, whatever the
//! commit did, and bytes that are not what their hash says are refused.

use std::collections::BTreeMap;

use hardwood_format::Malformed;
use hardwood_format::branch::Child;
use hardwood_format::leaf::Spill;
use hardwood_kernel::space::Space;
use hardwood_kernel::system::File;
use hardwood_kernel::tree::{At, Db, Error};
use hardwood_sim::Sim;

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;

/// Everything the space says: the end, the free extents, what waits, and what was dropped and not yet read.
type Said = (u64, Vec<(u64, u64)>, Vec<(u64, (u64, u64))>, Vec<(u64, Child, u8)>);

fn said(db: &Db<Sim>) -> Said {
    let mut waiting: Vec<_> = db.space().queued().collect();
    waiting.sort_unstable();
    (db.store().end(), db.space().free().collect(), waiting, db.dropped().collect())
}

/// Have the space be what the newest commit says of it, and say what that is.
fn loaded(db: &mut Db<Sim>) -> Said {
    let space = db.space_of(At::Newest).expect("it is there").expect("a commit says what the space is");
    db.adopt_space(space).expect("it is what the commit wrote");
    said(db)
}

#[test]
fn what_a_commit_says_of_the_space_is_the_space_it_leaves() {
    let mut db = Db::create(Sim::new(), PAGE, WHICH).expect("an empty file takes a database");
    assert_eq!(db.space_of(At::Newest), Ok(None));
    let row = |n: u32| format!("row/{n:08}").into_bytes();
    let mut held = BTreeMap::new();
    let (mut waited, mut dropped, mut freed) = (false, false, false);
    for commit in 0..60u32 {
        db.begin().expect("no write is open");
        let range = (std::ops::Bound::Unbounded, std::ops::Bound::Excluded(row(commit * 20)));
        match commit % 6 {
            0 => (0..2_000)
                .for_each(|n| _ = db.put(b"t", &row(n + commit), &[commit as u8; 120]).expect("a write is open")),
            // Hundreds of pages, more than a commit reads of what was dropped, and a value in pages of its own.
            1 => {
                (0..5_000).for_each(|n| _ = db.put(b"big", &row(n), &[commit as u8; 200]).expect("a write is open"));
                db.put(b"big", b"spilled", &vec![commit as u8; 30_000]).expect("a write is open");
            }
            2 => _ = db.delete_range(b"t", &range).expect("a write is open"),
            3 => assert_eq!(db.drop_tree(b"big"), Ok(true)),
            4 => (0..500).for_each(|n| _ = db.delete(b"t", &row(n * 3 + commit)).expect("a write is open")),
            _ => _ = db.put(b"other", b"k", b"v").expect("a write is open"),
        }
        db.commit().expect("it is committed");
        // Commits are held and let go, so that pages wait and then are free.
        if commit % 4 == 0 {
            held.insert(commit, db.hold());
        }
        if let Some(handle) = held.remove(&commit.wrapping_sub(8)) {
            db.let_go(handle).expect("it is held");
        }
        let left = said(&db);
        waited |= !left.2.is_empty();
        dropped |= !left.3.is_empty();
        freed |= !left.1.is_empty();
        // What the commit wrote of the space was so when it was written; a let go since frees more.
        if commit % 4 != 0 && held.len() < 3 {
            assert_eq!(loaded(&mut db), left, "commit {commit}");
        }
    }
    assert!(waited && dropped && freed, "something waited, was dropped and was free");
}

#[test]
fn what_a_commit_wrote_of_the_space_is_refused_when_it_is_not_what_its_hash_says() {
    let mut db = Db::create(Sim::new(), PAGE, WHICH).expect("an empty file takes a database");
    db.begin().expect("no write is open");
    db.put(b"t", b"k", b"v").expect("a write is open");
    db.commit().expect("it is committed");
    let space: Spill = db.space_of(At::Newest).expect("it is there").expect("it is written");
    let before = said(&db);
    let at = space.page.get() * u64::from(PAGE);
    let mut byte = [0];
    db.store().file().copy_out(at, &mut byte).expect("it is read");
    db.store_mut().file_mut().write(at, &[byte[0] ^ 1]).expect("it is written");
    assert_eq!(db.adopt_space(space), Err(Error::NotTheTree(Malformed::Reserved)));
    assert_eq!(said(&db), before, "the space is as it was");
}

/// Nothing waits that is of no pages.
#[test]
fn an_extent_of_no_pages_does_not_wait() {
    let mut space = Space::new();
    space.queue(3, (10, 0));
    assert_eq!(space.queued().count(), 0);
    space.queue(3, (10, 1));
    assert_eq!(space.queued().collect::<Vec<_>>(), vec![(3, (10, 1))]);
}

/// The runs of the pages that are free, without those that are leased or with them.
fn extents(free: &[bool], leased: &[bool], without: bool) -> Vec<(u64, u64)> {
    let mut extents: Vec<(u64, u64)> = Vec::new();
    for page in (0..free.len()).filter(|page| free[*page] && !(without && leased[*page])) {
        match extents.last_mut() {
            Some((first, pages)) if *first + *pages == page as u64 => *pages += 1,
            _ => extents.push((page as u64, 1)),
        }
    }
    extents
}

/// What is held out is given out to nothing and is said to be free, over spaces and leases drawn at random, and against
/// the pages one at a time.
#[test]
fn what_is_held_out_is_free_and_not_given() {
    let mut at = 7_u64;
    let mut draw = |below: u64| {
        at = at.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
        (at >> 33) % below
    };
    for _ in 0..2_000 {
        let mut space = Space::new();
        let mut free: Vec<bool> = (0..40).map(|_| draw(3) > 0).collect();
        free.iter().enumerate().filter(|(_, free)| **free).for_each(|(page, _)| space.give((page as u64, 1)));
        for _ in 0..3 {
            let mut leased = [false; 60];
            let leases: Vec<(u64, u64)> = (0..draw(4)).map(|_| (draw(45), 1 + draw(8))).collect();
            leases
                .iter()
                .for_each(|(first, pages)| (*first..first + pages).for_each(|page| leased[page as usize] = true));
            space.hold_out(&leases);
            let given = extents(&free, &leased, true);
            assert_eq!(space.free().collect::<Vec<_>>(), given);
            let all = extents(&free, &leased, false);
            assert_eq!(space.free_and_out(), all);
            assert!(space.most_free() >= all.len());
            let pages = 1 + draw(6);
            let smallest = given.iter().filter(|(_, held)| *held >= pages).min_by_key(|(first, held)| (*held, *first));
            assert_eq!(space.smallest(pages), smallest.map(|(first, _)| *first));
            // Something that waited is released, leased or not: what is leased of it is held out too.
            if let Some(page) = (0..40).find(|page| !free[*page] && draw(4) == 0) {
                space.queue(1, (page as u64, 1));
                space.release(1);
                free[page] = true;
                assert_eq!(space.free().collect::<Vec<_>>(), extents(&free, &leased, true));
                assert_eq!(space.free_and_out(), extents(&free, &leased, false));
            }
            // Something is given back meanwhile, beside what is held out or not.
            if let Some(page) = (0..40).find(|page| !free[*page] && draw(4) == 0) {
                space.give((page as u64, 1));
                free[page] = true;
            }
        }
    }
}

/// What is free past a ceiling is held out however far past it it lies: as far as the highest page there is.
#[test]
fn what_is_free_past_a_ceiling_is_held_out_however_far_it_lies() {
    let highest = (1 << 48) - 1;
    for ceiling in [1, 1 << 20, 1 << 32, 1 << 40, highest - 4] {
        let mut space = Space::new();
        let far = [(ceiling - 1, 1), (ceiling, 2), (ceiling + (1 << 33), 3), (highest - 2, 3)];
        far.iter().for_each(|extent| space.give(*extent));
        space.hold_out_past(Some(ceiling));
        assert_eq!(space.free().collect::<Vec<_>>(), vec![(ceiling - 1, 1)], "{ceiling}");
        space.hold_out_past(None);
        assert_eq!(space.free().map(|(_, pages)| pages).sum::<u64>(), 9, "{ceiling}");
    }
}
