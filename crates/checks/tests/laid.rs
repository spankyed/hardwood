//! A leaf or a branch a store laid is not held to its structure when that store reads it back (`docs/track.md`,
//! W26): the file is read and summed, and where the page carries the checksum and the stamp of the bytes laid, the
//! pass over its every cell is spared. What that gives up is said here by its failing input: a page rewritten in the
//! file, under the store that laid it, by bytes forged to that checksum and that stamp and not well formed. Such a
//! page is believed well formed. What still holds is that reading it is never a panic.

use std::ops::Bound;

use hardwood_format::page::{self, Kind};
use hardwood_kernel::store;
use hardwood_kernel::system::File;
use hardwood_kernel::tree::{At, Db};
use hardwood_sim::{Refusing, Sim};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: usize = 4096;
const ROWS: u32 = 400;
const ALL: (Bound<Vec<u8>>, Bound<Vec<u8>>) = (Bound::Unbounded, Bound::Unbounded);

fn key(n: u32) -> Vec<u8> {
    format!("k{n:06}").into_bytes()
}

/// A tree of a branch over some ten leaves, with a long key and a big value among its rows, committed by the store
/// that is given back: every leaf and branch of it is one the store laid.
fn made() -> Db<Sim> {
    let mut db = Db::create(Sim::new(), PAGE as u32, WHICH).expect("an empty file takes a database");
    db.begin().expect("no write is open");
    for n in 0..ROWS {
        db.put(b"t", &key(n), &[n as u8; 60]).expect("a write is open");
    }
    db.put(b"t", &[b'k'; 900], b"a long key's").expect("a write is open");
    db.put(b"t", &key(7), &[9; 9_000]).expect("a write is open");
    db.commit().expect("it is committed");
    db
}

/// The leaves and branches in the file, each whole by its own checksum: where it lies and what kind it is.
fn nodes(db: &Db<Sim>) -> Vec<(usize, Kind)> {
    let bytes = db.store().file().bytes();
    (1..bytes.len() / PAGE)
        .filter_map(|number| {
            let page = &bytes[number * PAGE..(number + 1) * PAGE];
            let header = page::Header::read(page).ok()?;
            let whole = page::checksum(page).ok()? == u32::from_le_bytes([page[4], page[5], page[6], page[7]]);
            (whole && matches!(header.kind, Kind::Leaf | Kind::Branch)).then_some((number, header.kind))
        })
        .collect()
}

/// Four bytes at `at` of `page` that bring its checksum to `to`, whatever the rest of it is: CRC32C is linear in
/// them, so what each of their bits moves is read once and the thirty-two are solved for.
fn forge(page: &mut [u8], at: usize, to: u32) {
    page[at..at + 4].fill(0);
    let base = page::checksum(page).expect("it has a header");
    let mut rows: Vec<(u32, u32)> = (0..32)
        .map(|bit| {
            page[at..at + 4].copy_from_slice(&(1_u32 << bit).to_le_bytes());
            (page::checksum(page).expect("it has a header") ^ base, 1 << bit)
        })
        .collect();
    let (mut want, mut patch) = (to ^ base, 0_u32);
    for bit in (0..32).rev() {
        let Some(pivot) = rows.iter().position(|(moves, _)| moves >> bit == 1) else { continue };
        let (moves, with) = rows.swap_remove(pivot);
        for row in &mut rows {
            if row.0 >> bit & 1 == 1 {
                *row = (row.0 ^ moves, row.1 ^ with);
            }
        }
        if want >> bit & 1 == 1 {
            want ^= moves;
            patch ^= with;
        }
    }
    assert_eq!(want, 0, "four bytes one after another reach every checksum");
    page[at..at + 4].copy_from_slice(&patch.to_le_bytes());
    assert_eq!(page::checksum(page), Ok(to));
}

/// Every way the store reads a tree, and in a build without checks a write into it: none may panic, whatever each
/// answers.
fn read_every_way(db: &mut Db<Sim>) -> u32 {
    let mut refused = 0;
    for n in (0..ROWS).step_by(3) {
        refused += u32::from(db.get(At::Newest, b"t", &key(n)).is_err());
    }
    refused += u32::from(db.get(At::Newest, b"t", &[b'k'; 900]).is_err());
    refused += u32::from(db.scan(At::Newest, b"t", &ALL, false, usize::MAX).is_err());
    refused += u32::from(db.scan(At::Newest, b"t", &ALL, true, 5).is_err());
    refused += u32::from(db.count(At::Newest, b"t", &ALL).is_err());
    // A write into it, where the build has no checks: a build with checks holds what a write loads to what its
    // parent's hash says of it, by an assertion, and so stops at a page forged in its content, well formed or not,
    // as it did before a store was spared anything.
    if !cfg!(debug_assertions) && db.begin().is_ok() {
        for n in (0..ROWS).step_by(40) {
            refused += u32::from(db.put(b"t", &key(n), b"put over").is_err());
        }
        refused += u32::from(db.delete_range(b"t", &(Bound::Included(key(100)), Bound::Excluded(key(140)))).is_err());
        refused += u32::from(db.commit().is_err());
    }
    refused
}

/// The input that says what W26 gives up. A leaf or a branch the store laid is rewritten in the file, beneath the
/// store, by bytes that carry its checksum and its stamp and are not what was laid: some of its bytes changed, and
/// four more chosen to bring the sum back. The store believes it well formed. Every read of it, and a write into it,
/// answers something and does not panic; and a store that did not lay the page, given the same file, holds it to its
/// structure as before.
// holds: store.spares-the-structure-of-what-it-laid
#[test]
fn a_laid_page_forged_to_its_checksum_and_stamp_is_read_without_a_panic() {
    let pages = nodes(&made());
    assert!(pages.len() >= 8 && pages.iter().any(|(_, kind)| *kind == Kind::Branch), "{pages:?}");
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = |below: usize| {
        state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (state >> 33) as usize % below
    };
    let (mut spared, mut refused, mut held) = (0, 0, 0);
    for trial in 0..600 {
        let (number, _) = pages[trial % pages.len()];
        let mut db = made();
        let was = db.store().file().bytes()[number * PAGE..(number + 1) * PAGE].to_vec();
        let sum = u32::from_le_bytes([was[4], was[5], was[6], was[7]]);
        let mut forged = was.clone();
        // Where the four bytes go: past the header, and within the first half of the page in half the trials, where
        // the cells' places are.
        let patch = 16 + next(if trial % 2 == 0 { PAGE / 2 } else { PAGE - 20 });
        for _ in 0..1 + next(6) {
            // The kind and the count of the header, or anything past it: not the checksum, and not the stamp.
            let at = match next(8) {
                0 => next(4),
                1..=4 => 16 + next(160),
                _ => 16 + next(PAGE - 16),
            };
            if !(patch..patch + 4).contains(&at) {
                forged[at] ^= 1 << next(8);
            }
        }
        forge(&mut forged, patch, sum);
        if forged == was {
            continue;
        }
        db.store_mut().file_mut().write((number * PAGE) as u64, &forged).expect("the file takes it");
        let before = db.store().structures_spared();
        refused += u32::from(read_every_way(&mut db) > 0);
        spared += db.store().structures_spared() - before;
        // A store that did not lay it is given the same file: it holds the page to its structure, or refuses it.
        let mut other = made();
        other.store_mut().file_mut().write((number * PAGE) as u64, &forged).expect("the file takes it");
        other.store().forget();
        let before = other.store().structures_held();
        let _ = read_every_way(&mut other);
        assert_eq!(other.store().structures_spared(), 0, "a store that forgot what it laid was spared a pass");
        held += other.store().structures_held() - before;
    }
    // The forged page was believed as the one laid in most trials, which is what is given up; and the reads refused
    // many of them for what they found there all the same.
    assert!(spared >= 1_000, "{spared} passes spared over the trials");
    assert!(refused >= 50, "{refused} trials in which a read refused the forged page");
    assert!(held >= 1_000, "{held} pages held to their structure by a store that laid none");
}

/// What is noted of a page is the checksum and the stamp of the bytes laid, both: a page in the file that carries
/// another stamp with that checksum, or another checksum with that stamp, is not the page laid, and is held to its
/// structure as any page read is. And nothing is believed of a laid page until the file is summed: one that is not
/// whole in the file is damage to the store that laid it too.
// holds: store.spares-the-structure-of-what-it-laid
#[test]
fn a_page_in_the_file_that_is_not_the_one_laid_by_its_sum_or_its_stamp_is_not_spared() {
    let leaf = |db: &Db<Sim>| nodes(db).into_iter().find(|(_, kind)| *kind == Kind::Leaf).expect("it has a leaf").0;
    let read = |db: &Db<Sim>, number: usize| {
        let page = hardwood_format::PageNumber::new(number as u64).expect("it is no zero");
        let bytes = db.store().page(&mut store::Kept::default(), page, None).expect("it is whole");
        let header = page::Header::read(&bytes).expect("it has a header");
        let carried = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        (db.store().structure_held(page, (carried, header.stamp)), db.store().structures_spared())
    };
    // The page as it was laid: read back, its structure is held and a pass was spared.
    let db = made();
    let number = leaf(&db);
    assert_eq!(read(&db, number), (true, 1), "the page laid is believed well formed as it is read back");
    // Another stamp, forged to the checksum laid.
    let mut db = made();
    let mut forged = db.store().file().bytes()[number * PAGE..(number + 1) * PAGE].to_vec();
    let sum = u32::from_le_bytes([forged[4], forged[5], forged[6], forged[7]]);
    forged[8] ^= 1;
    forge(&mut forged, PAGE - 8, sum);
    db.store_mut().file_mut().write((number * PAGE) as u64, &forged).expect("the file takes it");
    assert_eq!(read(&db, number), (false, 0), "a page of another stamp was taken for the one laid by its checksum");
    // Another checksum, under the stamp laid.
    let mut db = made();
    let mut other = db.store().file().bytes()[number * PAGE..(number + 1) * PAGE].to_vec();
    other[PAGE - 1] ^= 1;
    page::seal(&mut other).expect("it has a header");
    db.store_mut().file_mut().write((number * PAGE) as u64, &other).expect("the file takes it");
    assert_eq!(read(&db, number), (false, 0), "a page of another checksum was taken for the one laid by its stamp");
    // Not whole in the file: nothing was believed of it for having been laid.
    let mut db = made();
    let mut torn = db.store().file().bytes()[number * PAGE..(number + 1) * PAGE].to_vec();
    torn[PAGE - 1] ^= 1;
    db.store_mut().file_mut().write((number * PAGE) as u64, &torn).expect("the file takes it");
    let page = hardwood_format::PageNumber::new(number as u64).expect("it is no zero");
    let answer =
        db.store().page(&mut store::Kept::default(), page, Some((sum, page::Header::read(&torn).unwrap().stamp)));
    assert!(matches!(answer, Err(store::Error::Damaged { .. })), "a laid page torn in the file was read: {answer:?}");
}

/// A store a hold's readers share lays nothing, and notes nothing it is told: every page it reads is held to its
/// structure.
#[test]
fn a_reading_store_notes_nothing() {
    let db = made();
    let (number, _) = nodes(&db).into_iter().find(|(_, kind)| *kind == Kind::Leaf).expect("it has a leaf");
    let reading = store::Store::reading(db.store().file().clone()).expect("it is a database");
    let bytes = &db.store().file().bytes()[number * PAGE..(number + 1) * PAGE];
    let page = hardwood_format::PageNumber::new(number as u64).expect("it is no zero");
    reading.laid(page, bytes[..page::Header::BYTES].try_into().expect("it is a header long"));
    assert_eq!(reading.laid_unread(), 0, "a reading store noted a page");
    let read = reading.page(&mut store::Kept::default(), page, None).expect("it is whole");
    let carried = u32::from_le_bytes([read[4], read[5], read[6], read[7]]);
    let stamp = page::Header::read(&read).expect("it has a header").stamp;
    assert!(!reading.structure_held(page, (carried, stamp)), "a reading store believed a page well formed unread");
    assert_eq!(reading.structures_spared(), 0);
}

/// A commit whose pages the system refuses part-way leaves nothing noted of them: the store is told what was laid
/// once every write of the build has been taken, and of a build stopped before that, nothing. The leaves it lays lie
/// in several runs, a write each, so that a build is stopped with some of them written.
#[cfg(debug_assertions)]
#[test]
fn a_build_stopped_among_its_writes_leaves_no_page_noted() {
    const WIDE: u32 = 3_000;
    let mut stopped = 0;
    for seed in 0..40 {
        let mut db = Db::create(Sim::new(), PAGE as u32, WHICH).expect("an empty file takes a database");
        db.begin().expect("no write is open");
        for n in 0..WIDE {
            db.put(b"t", &key(n), &[1; 60]).expect("a write is open");
        }
        db.commit().expect("it is committed");
        // A row put over in every tenth leaf or so, commit after commit: what each frees is here and there in the
        // file, and the commit after it lays its leaves there, a run a leaf.
        let scattered = |db: &mut Db<Sim>, round: u32| {
            db.begin().expect("no write is open");
            for n in ((round * 37) % 500..WIDE).step_by(500) {
                db.put(b"t", &key(n), &[round as u8; 60]).expect("a write is open");
            }
        };
        for round in 0..4 {
            scattered(&mut db, round);
            db.commit().expect("it is committed");
        }
        let (noted, held, written) = (db.store().laid_unread(), db.laid_held(), db.runs_written());
        scattered(&mut db, 4);
        db.store_mut().file_mut().refuse(Refusing { seed, write: 4, ..Refusing::default() });
        let committed = db.commit();
        db.store_mut().file_mut().refuse_no_more();
        let runs = db.runs_written().1 - written.1;
        assert!(runs >= 5, "seed {seed}: the commit laid its pages in {runs} runs");
        // Stopped before the build's last write was taken: what a build with checks holds at the write, it holds
        // after them all.
        if committed.is_err() && db.laid_held() == held {
            stopped += 1;
            assert!(db.store().laid_unread() <= noted, "seed {seed}: a page of a build stopped was noted");
        }
    }
    assert!(stopped >= 10, "{stopped} commits stopped among their writes");
}

/// What is noted is bounded by the file: a note is a bit of the page's own place in what the store believes, gone
/// when the page is read back, written again or forgotten. A store that commits again and again and reads nothing
/// has no more of them than it has leaves and branches in the file.
#[test]
fn what_a_store_notes_of_the_pages_it_laid_is_no_more_than_the_file_has() {
    let mut db = made();
    let mut most = 0;
    for round in 0..200_u32 {
        db.begin().expect("no write is open");
        for n in (round % 7..ROWS).step_by(7) {
            db.put(b"t", &key(n), &[round as u8; 60]).expect("a write is open");
        }
        db.commit().expect("it is committed");
        let (noted, pages) = (db.store().laid_unread(), db.store().end() - 1);
        assert!(noted <= pages, "{noted} pages noted of a file of {pages}");
        most = most.max(noted);
    }
    assert!(most >= 5, "{most} pages noted at most: the store noted what it laid");
    let pages = db.store().end() - 1;
    assert!(pages <= 400, "{pages} pages after 200 commits over the same rows");
    // Read back, each is believed and its note is gone.
    for n in 0..ROWS {
        db.get(At::Newest, b"t", &key(n)).expect("it is read");
    }
    let left = db.store().laid_unread();
    assert!(left <= most, "{left} noted after every row was read");
    db.store().forget();
    assert_eq!(db.store().laid_unread(), 0, "a store that forgot everything has a page noted");
}

/// A build with checks holds every leaf and branch it lays to its structure as it writes them, as a read would: the
/// pass the store is spared is made there, in every test and every simulated run.
#[cfg(debug_assertions)]
#[test]
fn a_build_with_checks_holds_what_it_lays_to_its_structure_at_the_write() {
    let db = made();
    let laid = nodes(&db).len() as u64;
    assert!(db.laid_held() >= laid, "{} held at the write of {laid} leaves and branches in the file", db.laid_held());
}
