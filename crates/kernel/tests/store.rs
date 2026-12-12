//! The page store over the simulated file: what it gives is what was written, what it believes it has checked,
//! and a call the system refuses has changed nothing.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::rc::Rc;

use hardwood_format::file::Header;
use hardwood_format::leaf::{Cell, Part, Writer};
use hardwood_format::page;
use hardwood_format::seq::Seq;
use hardwood_format::{Malformed, PageNumber};
use hardwood_kernel::store::{Error, Expected, GROWS_BY, Kept, Store};
use hardwood_kernel::system::{Fault, File};
use hardwood_sim::{Call, Refusing, Sim};

const PAGE: usize = 4096;
const WHICH: [u8; 16] = *b"a database's own";

/// A leaf of one cell, whole, that says which page it was made for.
fn leaf(number: u64, stamp: Seq) -> Vec<u8> {
    let mut bytes = vec![0; PAGE];
    let mut writer = Writer::new(&mut bytes, stamp, b"page ").expect("a page has room");
    let key = number.to_be_bytes();
    writer.push(&Cell { key: Part::whole(&key), value: Part::whole(b"is this one") }).expect("it has room");
    writer.finish();
    bytes
}

/// What a parent would say of a page.
fn said(bytes: &[u8]) -> Expected {
    (page::checksum(bytes).expect("it is a page"), page::Header::read(bytes).expect("it is").stamp)
}

fn made() -> Store<Sim> {
    Store::create(Sim::new(), PAGE as u32, WHICH).expect("an empty file takes a database")
}

fn number(page: u64) -> PageNumber {
    PageNumber::new(page).expect("it is within 48 bits")
}

#[test]
fn a_database_is_made_in_an_empty_file_and_opened_as_what_was_made() {
    let store = made();
    assert_eq!((store.page_size(), store.database(), store.end()), (PAGE, WHICH, 1));
    let file = store.file().clone();
    assert_eq!(file.len(), GROWS_BY * PAGE as u64);
    assert!(file.bytes()[36..].iter().all(|byte| *byte == 0));
    let again = Store::open(file.clone()).expect("it is a database");
    assert_eq!((again.page_size(), again.database(), again.end()), (PAGE, WHICH, GROWS_BY));
    assert_eq!(Store::create(file, PAGE as u32, WHICH).err(), Some(Error::NotEmpty));
    let size = Store::create(Sim::new(), 5000, WHICH).err();
    assert_eq!(size, Some(Error::NotADatabase(Malformed::PageSize(5000))));
}

/// Making a database grows the file and then writes its header. Refused at either, what is left is an empty
/// file or one that begins with zeros: it is not yet made, it is made again, and it comes out as one made at
/// once does.
#[test]
fn a_making_that_was_refused_is_made_again_and_comes_out_the_same() {
    let once = made().file().clone();
    for refused in [Call::Grow, Call::Write] {
        let file = Shared(Rc::new(RefCell::new(Sim::new())));
        file.0.borrow_mut().refuse_next(refused);
        let cut_short = Store::create(file.clone(), PAGE as u32, WHICH).err();
        assert!(matches!(cut_short, Some(Error::System(_))), "{refused:?}: {cut_short:?}");
        assert_eq!(Store::open(file.clone()).err(), Some(Error::NotYetMade), "{refused:?}");
        Store::create(file.clone(), PAGE as u32, WHICH).expect("it holds no database yet");
        assert!(file.0.borrow().bytes() == once.bytes(), "{refused:?}");
    }
    // A file that is longer than one made here and all zeros is not yet made either, and keeps its length.
    let mut long = Sim::new();
    long.grow(100 * PAGE as u64).expect("it grows");
    let made = Store::create(long, PAGE as u32, WHICH).expect("it holds no database yet");
    assert_eq!((made.file().len(), made.end()), (100 * PAGE as u64, 1));
}

/// A store over a file that is lent leaves the file with its owner, whether the store was made or not.
#[test]
fn a_file_lent_to_a_store_is_still_its_owner_s_after_a_refusal() {
    let mut file = Sim::new();
    file.refuse_next(Call::Write);
    assert!(matches!(Store::create(&mut file, PAGE as u32, WHICH).err(), Some(Error::System(_))));
    assert_eq!(file.asked(Call::Write), (1, 1));
    let end = Store::create(&mut file, PAGE as u32, WHICH).expect("it is made again").end();
    assert_eq!((end, file.asked(Call::Write)), (1, (2, 1)));
    assert_eq!(Store::open(&mut file).map(|store| store.end()), Ok(GROWS_BY));
}

#[test]
fn what_is_not_a_database_is_refused_for_what_it_is() {
    assert_eq!(Store::open(Sim::new()).err(), Some(Error::NotYetMade));
    let mut other = Sim::new();
    other.grow(PAGE as u64).expect("it grows");
    other.write(0, b"something else").expect("it is within the file");
    assert_eq!(Store::open(other.clone()).err(), Some(Error::NotADatabase(Malformed::NotADataFile)));
    assert_eq!(Store::create(other, PAGE as u32, WHICH).err(), Some(Error::NotEmpty));
    let mut ragged = made().file().clone();
    ragged.grow(GROWS_BY * PAGE as u64 + 1).expect("it grows");
    let ragged = Store::open(ragged).err();
    assert_eq!(ragged, Some(Error::Ragged { file: GROWS_BY * PAGE as u64 + 1, page: PAGE as u32 }));
}

#[test]
fn pages_are_given_in_runs_from_the_end_and_read_as_they_were_written() {
    let mut store = made();
    let mut kept = Kept::new(4);
    assert_eq!(store.take(3), Ok(number(1)));
    assert_eq!(store.take(2), Ok(number(4)));
    assert_eq!(store.end(), 6);
    for page in 1..6 {
        store.write(number(page), &leaf(page, Seq::new(1, page as u32))).expect("it was given out");
    }
    for page in (1..6).rev() {
        let read = store.page(&mut kept, number(page), None).expect("it was written");
        assert_eq!(*read, *leaf(page, Seq::new(1, page as u32)));
    }
    // The file's first page is no tree's, and neither is one never given out.
    for page in [0, 6, 1 << 40] {
        assert_eq!(store.page(&mut kept, number(page), None).err(), Some(Error::NoSuchPage(number(page))));
        assert_eq!(store.write(number(page), &leaf(page, Seq::NONE)).err(), Some(Error::NoSuchPage(number(page))));
    }
    assert_eq!(store.write(number(1), &[0; 100]).err(), Some(Error::NotAPage(100)));
    // A run past what the file has room for grows it, a chunk at a time.
    assert_eq!(store.take(GROWS_BY), Ok(number(6)));
    assert_eq!(store.file().len(), 2 * GROWS_BY * PAGE as u64);
}

/// A page forgotten is forgotten whole: its number goes out of the order it was kept in as it goes out of what is
/// kept. A reader's pages are lent from one snapshot to the next (R7), and each begin forgets the root and reads it
/// again, so a number left in the order would be one more at every begin for as long as the process reads, and
/// would later push out the page then kept at it.
#[test]
fn a_page_forgotten_leaves_nothing_of_itself_in_the_order_it_was_kept_in() {
    let mut store = made();
    assert_eq!(store.take(5), Ok(number(1)));
    for page in 1..6 {
        store.write(number(page), &leaf(page, Seq::new(1, page as u32))).expect("it was given out");
    }
    let mut kept = Kept::new(4);
    // A thousand begins: the root forgotten and read again at each.
    for _ in 0..1_000 {
        kept.forget(number(1));
        store.page(&mut kept, number(1), None).expect("it was written");
    }
    assert_eq!(kept.numbers(), 1, "as many numbers are in the order as pages are kept");
    // Four more fill what is kept and push the first out, which is read again and kept: the oldest is then the
    // second, and it goes. The first, kept last, is not read from the file again.
    for page in [2, 3, 4, 5, 1] {
        store.page(&mut kept, number(page), None).expect("it was written");
    }
    let copies = store.file().asked(Call::CopyOut).0;
    store.page(&mut kept, number(1), None).expect("it was written");
    assert_eq!(store.file().asked(Call::CopyOut).0, copies, "the page kept last is still kept");
    assert_eq!(kept.numbers(), 4);
}

/// A branch of one entry, whole, that says which page it was made for.
fn branch(number: u64, stamp: Seq) -> Vec<u8> {
    let mut bytes = vec![0; PAGE];
    let mut writer = hardwood_format::branch::Writer::new(&mut bytes, stamp, b"page ", 0).expect("a page has room");
    let child = hardwood_format::branch::Child {
        page: self::number(number + 100),
        checksum: 0,
        stamp,
        interval: stamp,
        count: 1,
        hash: [0; 16],
    };
    writer.push(&hardwood_format::branch::Entry { key: Part::whole(b""), child, summary: &[] }).expect("it has room");
    writer.finish();
    bytes
}

/// Branches and leaves are kept apart, each to its own bound: a branch is pushed out by a branch and never by a
/// leaf, and a leaf by a leaf and never by a branch. A branch forgotten leaves no number of itself, and neither
/// does a leaf whose number is used again for a branch.
#[test]
fn a_branch_is_kept_until_branches_push_it_out_and_a_leaf_until_leaves_do() {
    let mut store = made();
    assert_eq!(store.take(12), Ok(number(1)));
    let stamp = |page: u64| Seq::new(1, page as u32);
    for page in 1..=3 {
        store.write(number(page), &branch(page, stamp(page))).expect("it was given out");
    }
    for page in 4..=12 {
        store.write(number(page), &leaf(page, stamp(page))).expect("it was given out");
    }
    let mut kept = Kept::new(2);
    let copies = |store: &Store<Sim>| store.file().asked(Call::CopyOut).0;
    let read = |store: &Store<Sim>, kept: &mut Kept, page: u64| {
        let before = copies(store);
        store.page(kept, number(page), None).expect("it was written");
        copies(store) - before
    };
    // Two branches, then leaves past the bound: the branches are still kept.
    assert_eq!([read(&store, &mut kept, 1), read(&store, &mut kept, 2)], [1, 1]);
    for page in 4..=9 {
        assert_eq!(read(&store, &mut kept, page), 1);
    }
    assert_eq!([read(&store, &mut kept, 1), read(&store, &mut kept, 2)], [0, 0], "no leaf pushed a branch out");
    assert_eq!([read(&store, &mut kept, 8), read(&store, &mut kept, 9)], [0, 0], "the last two leaves are kept");
    assert_eq!(read(&store, &mut kept, 7), 1, "and the one before them is not");
    assert_eq!(kept.numbers(), 4);
    // A third branch pushes the first out, and no leaf.
    assert_eq!(read(&store, &mut kept, 3), 1);
    assert_eq!(read(&store, &mut kept, 1), 1, "the oldest branch went");
    assert_eq!([read(&store, &mut kept, 9), read(&store, &mut kept, 7)], [0, 0], "no branch pushed a leaf out");
    assert_eq!(kept.numbers(), 4);
    // A branch forgotten a thousand times leaves no number of itself: it is kept once read again, and the other
    // branch with it, where a number left behind would be taken for the oldest and push one of them out.
    for _ in 0..1_000 {
        kept.forget(number(1));
        assert_eq!(read(&store, &mut kept, 1), 1);
    }
    assert_eq!(kept.numbers(), 4);
    assert_eq!([read(&store, &mut kept, 1), read(&store, &mut kept, 3)], [0, 0], "both branches are kept");
    // A leaf's number used again for a branch: the page kept is replaced, and its number is a branch's now. Two
    // leaves after it leave it kept, where a leaf's number would have gone.
    let (was, is) = (leaf(9, stamp(9)), branch(9, Seq::new(2, 1)));
    assert_eq!(*store.page(&mut kept, number(9), Some(said(&was))).expect("it is the child"), *was);
    store.write(number(9), &is).expect("it was given out");
    assert_eq!(*store.page(&mut kept, number(9), Some(said(&is))).expect("it is the child now"), *is);
    assert_eq!(kept.numbers(), 3, "the leaf's number went, and the branch's pushed the oldest branch out");
    assert_eq!([read(&store, &mut kept, 10), read(&store, &mut kept, 11), read(&store, &mut kept, 12)], [1, 1, 1]);
    assert_eq!(read(&store, &mut kept, 9), 0, "a branch at a number that was a leaf's is kept as a branch");
    assert_eq!(kept.numbers(), 4);
}

/// What is kept and cleared is kept no longer, no page of it and no number, and as many are kept after as before.
#[test]
fn what_is_kept_and_cleared_is_read_from_the_file_again_and_as_many_are_kept_after() {
    let mut store = made();
    assert_eq!(store.take(6), Ok(number(1)));
    for page in 1..=3 {
        store.write(number(page), &branch(page, Seq::new(1, page as u32))).expect("it was given out");
    }
    for page in 4..=6 {
        store.write(number(page), &leaf(page, Seq::new(1, page as u32))).expect("it was given out");
    }
    let mut kept = Kept::new(2);
    let read = |store: &Store<Sim>, kept: &mut Kept, page: u64| {
        let before = store.file().asked(Call::CopyOut).0;
        store.page(kept, number(page), None).expect("it was written");
        store.file().asked(Call::CopyOut).0 - before
    };
    for page in [1, 2, 4, 5] {
        assert_eq!(read(&store, &mut kept, page), 1);
    }
    assert_eq!(kept.numbers(), 4);
    kept.clear();
    assert_eq!(kept.numbers(), 0);
    // Each is read from the file again, and the two of each kind read last are kept: no number from before the
    // clearing is there to be taken for the oldest.
    for page in [1, 2, 4, 5] {
        assert_eq!(read(&store, &mut kept, page), 1, "page {page} was kept across the clearing");
    }
    for page in [1, 2, 4, 5] {
        assert_eq!(read(&store, &mut kept, page), 0, "page {page} is kept");
    }
    // And two of each are kept, as before.
    assert_eq!([read(&store, &mut kept, 3), read(&store, &mut kept, 6)], [1, 1]);
    assert_eq!([read(&store, &mut kept, 1), read(&store, &mut kept, 4)], [1, 1], "the first of each went");
    assert_eq!(kept.numbers(), 4);
}

/// What a database keeps is 256 pages that are not branches and 1,024 that are: the page brought in before those is
/// the one that goes, of each kind.
#[test]
fn a_database_keeps_256_leaves_and_1_024_branches() {
    let mut store = made();
    let (branches, leaves) = (1..=1_025_u64, 1_026..=1_282_u64);
    assert_eq!(store.take(1_282), Ok(number(1)));
    for page in branches.clone() {
        store.write(number(page), &branch(page, Seq::new(1, page as u32))).expect("it was given out");
    }
    for page in leaves.clone() {
        store.write(number(page), &leaf(page, Seq::new(1, page as u32))).expect("it was given out");
    }
    let mut kept = Kept::default();
    let read = |store: &Store<Sim>, kept: &mut Kept, page: u64| {
        let before = store.file().asked(Call::CopyOut).0;
        store.page(kept, number(page), None).expect("it was written");
        store.file().asked(Call::CopyOut).0 - before
    };
    // All but the last of each kind: every one is kept.
    for page in branches.clone().take(1_024).chain(leaves.clone().take(256)) {
        assert_eq!(read(&store, &mut kept, page), 1);
    }
    assert_eq!(kept.numbers(), 1_024 + 256);
    for page in branches.clone().take(1_024).chain(leaves.clone().take(256)) {
        assert_eq!(read(&store, &mut kept, page), 0, "page {page} is kept");
    }
    // One more of each: the first of each goes, and the second does not.
    assert_eq!([read(&store, &mut kept, 1_025), read(&store, &mut kept, 1_282)], [1, 1]);
    assert_eq!(kept.numbers(), 1_024 + 256);
    assert_eq!([read(&store, &mut kept, 2), read(&store, &mut kept, 1_027)], [0, 0], "the second of each is kept");
    assert_eq!([read(&store, &mut kept, 1), read(&store, &mut kept, 1_026)], [1, 1], "the first of each went");
}

/// Pages one after another written in one call read as each was written alone, and the call asks the system once. A
/// run that is not a whole number of pages, or one that is none, is refused, and so is one that reaches a page not
/// given out, or the file's first: nothing of it is written.
#[test]
fn a_run_of_pages_is_written_in_one_call_and_one_that_is_not_whole_pages_given_out_is_refused() {
    let mut store = made();
    let mut kept = Kept::new(4);
    assert_eq!(store.take(4), Ok(number(1)));
    let run: Vec<u8> = (2..5).flat_map(|page| leaf(page, Seq::new(1, page as u32))).collect();
    let before = store.file().asked(Call::Write).0;
    store.write_pages(number(2), &run).expect("they were given out");
    assert_eq!(store.file().asked(Call::Write).0, before + 1, "one call for the run");
    for page in 2..5 {
        let read = store.page(&mut kept, number(page), None).expect("it was written");
        assert_eq!(*read, *leaf(page, Seq::new(1, page as u32)));
    }
    let file = store.file().bytes().to_vec();
    assert_eq!(store.write_pages(number(1), &[]).err(), Some(Error::NotAPage(0)));
    assert_eq!(store.write_pages(number(1), &run[..PAGE + 100]).err(), Some(Error::NotAPage(PAGE + 100)));
    // Pages 3 to 5: the last was never given out. Page 0 is no tree's.
    assert_eq!(store.write_pages(number(3), &run).err(), Some(Error::NoSuchPage(number(3))));
    assert_eq!(store.write_pages(number(0), &run[..PAGE]).err(), Some(Error::NoSuchPage(number(0))));
    assert!(store.file().bytes() == file, "nothing of a refused run is written");
}

/// A store is given out to the end another process's commit says it is, and the file is not grown for it: followed
/// outside the writer lock, a grow could set the file shorter than another process had just grown it.
#[test]
fn a_store_is_given_out_to_the_end_a_commit_says_and_never_grown_for_it() {
    let mut store = made();
    let grows = |store: &Store<Sim>| store.file().asked(Call::Grow).0;
    let (len, grown) = (store.file().len(), grows(&store));
    assert_eq!(len, GROWS_BY * PAGE as u64);
    for end in [5, GROWS_BY, GROWS_BY + 1, 3 * GROWS_BY + 1, 1 << 48] {
        assert_eq!(store.given_out(end), Ok(()));
        assert_eq!((store.end(), store.file().len(), grows(&store)), (end, len, grown), "{end}");
    }
    // Pages given out since are given out still: the end is what the commit says, lower too.
    assert_eq!(store.given_out(7), Ok(()));
    assert_eq!(store.end(), 7);
    // One past the last end a page number allows is no page, and the store refuses it without asking.
    assert_eq!(store.given_out((1 << 48) + 1), Err(Error::System(Fault::Full)));
    assert_eq!((store.end(), grows(&store)), (7, grown));
}

/// A store just made knows the room its file has, as long as the file is: the least a database begins with, or more
/// where the file was longer already.
#[test]
fn a_store_just_made_has_the_room_of_its_whole_file() {
    assert_eq!(made().room(), GROWS_BY);
    let mut file = Sim::new();
    file.grow(3 * GROWS_BY * PAGE as u64).expect("the system has room");
    let store = Store::create(file, PAGE as u32, WHICH).expect("a file of zeros takes a database");
    assert_eq!((store.room(), store.file().asked(Call::Grow).0), (3 * GROWS_BY, 1));
}

/// Under the writer lock the file is made to hold what is written: a chunk at a time where it has no room, and not
/// where it has.
#[test]
fn a_write_past_the_end_of_the_file_grows_it_a_chunk_at_a_time() {
    let mut store = made();
    let grows = |store: &Store<Sim>| store.file().asked(Call::Grow).0;
    let grown = grows(&store);
    store.given_out(3 * GROWS_BY + 2).expect("a commit says so");
    // A fill is into what a lease made the file hold, and never grows it.
    assert!(matches!(store.fill(number(GROWS_BY), &[7; PAGE]), Err(Error::System(Fault::PastTheEnd { .. }))));
    assert_eq!((store.file().len(), grows(&store)), (GROWS_BY * PAGE as u64, grown));
    let last = number(GROWS_BY - 1);
    store.write(last, &leaf(last.get(), Seq::NONE)).expect("it was given out");
    assert_eq!((store.file().len(), grows(&store)), (GROWS_BY * PAGE as u64, grown));
    let past = number(GROWS_BY + 1);
    store.write(past, &leaf(past.get(), Seq::NONE)).expect("it was given out");
    assert_eq!((store.file().len(), grows(&store)), (2 * GROWS_BY * PAGE as u64, grown + 1));
    store.write_spilled(number(3 * GROWS_BY), &[7; 2 * PAGE]).expect("it was given out");
    assert_eq!(store.file().len(), 4 * GROWS_BY * PAGE as u64);
    // As far as a page number goes, the system is asked, which refuses here.
    store.given_out(1 << 48).expect("a commit says so");
    store.file_mut().refuse_next(Call::Grow);
    assert_eq!(store.room_for(1 << 48), Err(Error::System(Fault::Full)));
    assert_eq!(grows(&store), grown + 3);
}

/// What a store knows of the file's length without asking (W11): nothing until it asks, then exactly, by its own grows
/// and cuts; and nothing again where a grow or a cut was refused, which leaves the file as long as the system left
/// it, until it asks again.
#[test]
fn a_store_knows_the_length_by_its_own_grows_and_cuts_and_forgets_it_where_one_is_refused() {
    let mut store = made();
    assert_eq!(store.length(), None, "not asked");
    store.measure();
    assert_eq!(store.length(), Some(store.file().len()));
    store.room_for(3 * GROWS_BY).expect("it grows");
    assert_eq!(store.length(), Some(store.file().len()), "by its own grow");
    assert_eq!(store.file().len(), 3 * GROWS_BY * PAGE as u64);
    store.file_mut().refuse_next(Call::Grow);
    assert_eq!(store.room_for(5 * GROWS_BY), Err(Error::System(Fault::Full)));
    assert_eq!(store.length(), None, "a grow refused");
    store.room_for(5 * GROWS_BY).expect("it grows, asked first");
    assert_eq!(store.length(), Some(5 * GROWS_BY * PAGE as u64), "known again");
    store.cut(4 * GROWS_BY).expect("it cuts");
    assert_eq!(store.length(), Some(store.file().len()), "by its own cut");
    assert_eq!(store.file().len(), 4 * GROWS_BY * PAGE as u64);
    store.file_mut().refuse_next(Call::Cut);
    assert!(store.cut(2 * GROWS_BY).is_err());
    assert_eq!(store.length(), None, "a cut refused");
    store.measure();
    assert_eq!(store.length(), Some(4 * GROWS_BY * PAGE as u64));
    store.forget_length();
    assert_eq!(store.length(), None, "another has held the lock");
}

/// Two readers of one store, each with what it has kept: a page a reader keeps is not read from the file again,
/// and neither reader needs the store to itself.
#[test]
fn readers_read_through_a_store_they_share_and_keep_their_own_pages() {
    let mut store = made();
    store.take(3).expect("there is room");
    for page in 1..4 {
        store.write(number(page), &leaf(page, Seq::NONE)).expect("it was given out");
    }
    let store = &store;
    let reads = || store.file().asked(Call::CopyOut).0;
    let (mut one, mut other) = (Kept::new(2), Kept::new(2));
    let held = store.page(&mut one, number(3), None).expect("it is there");
    store.page(&mut one, number(2), None).expect("it is there");
    let before = reads();
    // Kept by the one, and not by the other, which reads it from the file.
    store.page(&mut one, number(3), None).expect("it is there");
    assert_eq!(reads(), before);
    store.page(&mut other, number(3), None).expect("it is there");
    assert_eq!(reads(), before + 1);
    // Two are kept, and the one brought in first is the one that goes.
    store.page(&mut one, number(1), None).expect("it is there");
    store.page(&mut one, number(3), None).expect("it is there");
    assert_eq!(reads(), before + 3);
    // What was handed out stays whole in the hand that has it, whatever is kept.
    assert_eq!(*held, *leaf(3, Seq::NONE));
}

#[test]
fn a_page_that_is_not_whole_poisons_the_store_and_is_no_panic() {
    let mut store = made();
    store.take(2).expect("there is room");
    store.write(number(1), &leaf(1, Seq::NONE)).expect("it was given out");
    store.write(number(2), &leaf(2, Seq::NONE)).expect("it was given out");
    // The file as another session finds it, with one bit of the second page changed.
    let mut file = store.file().clone();
    let mut bit = [0];
    file.copy_out(2 * PAGE as u64 + 100, &mut bit).expect("it is there");
    file.write(2 * PAGE as u64 + 100, &[bit[0] ^ 1]).expect("it is there");
    let mut store = Store::open(file).expect("it is a database");
    let mut kept = Kept::new(8);
    assert!(store.page(&mut kept, number(1), None).is_ok());
    let damaged = store.page(&mut kept, number(2), None).err();
    assert!(matches!(damaged, Some(Error::Damaged { page, why: Malformed::Checksum { .. } }) if page == number(2)));
    assert!(store.is_poisoned());
    assert_eq!(store.page(&mut kept, number(1), None).err(), Some(Error::Poisoned));
    assert_eq!(store.take(1).err(), Some(Error::Poisoned));
    assert_eq!(store.write(number(1), &leaf(1, Seq::NONE)).err(), Some(Error::Poisoned));
    assert_eq!(store.sync().err(), Some(Error::Poisoned));
}

/// A page left at its earlier content is whole. What its parent says of it is what tells it, of a page fresh
/// from the file.
#[test]
fn a_whole_page_from_the_file_that_is_not_what_its_parent_has_poisons_the_store() {
    let (earlier, later) = (leaf(1, Seq::new(1, 1)), leaf(1, Seq::new(1, 2)));
    let mut store = made();
    store.take(1).expect("there is room");
    store.write(number(1), &earlier).expect("it was given out");
    let mut kept = Kept::new(8);
    assert!(store.page(&mut kept, number(1), Some(said(&earlier))).is_ok());
    // Kept or not, it is read from the file again before it is called damage, and the file has the earlier one.
    let not_the_child = Some(Error::NotTheChild { page: number(1) });
    assert_eq!(store.page(&mut kept, number(1), Some(said(&later))).err(), not_the_child);
    assert_eq!(store.page(&mut kept, number(1), None).err(), Some(Error::Poisoned));
}

/// One simulated file under two stores, as two processes have one file.
#[derive(Clone)]
struct Shared(Rc<RefCell<Sim>>);

impl File for Shared {
    fn len(&self) -> u64 {
        self.0.borrow().len()
    }

    fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
        self.0.borrow().copy_out(at, into)
    }

    fn compare(&self, at: u64, len: usize, with: &[u8]) -> Result<Ordering, Fault> {
        self.0.borrow().compare(at, len, with)
    }

    fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
        self.0.borrow_mut().write(at, bytes)
    }

    fn grow(&mut self, len: u64) -> Result<(), Fault> {
        self.0.borrow_mut().grow(len)
    }

    fn sync(&mut self) -> Result<(), Fault> {
        self.0.borrow_mut().sync()
    }
}

/// A page number is used again. A reader that kept the page that was there, and is now told by a parent of the
/// page that is there, is given the new page from the file and nothing is poisoned: what it kept was not the
/// file. The page is written through another store over the same file, as another process would write it.
#[test]
fn a_page_kept_from_before_its_number_was_used_again_is_read_again_and_is_no_damage() {
    let file = Shared(Rc::new(RefCell::new(Sim::new())));
    let mut writer = Store::create(file.clone(), PAGE as u32, WHICH).expect("an empty file takes a database");
    writer.take(1).expect("there is room");
    let (earlier, later) = (leaf(1, Seq::new(1, 1)), leaf(1, Seq::new(1, 2)));
    writer.write(number(1), &earlier).expect("it was given out");
    let reader = Store::open(file).expect("it is a database");
    let mut kept = Kept::new(8);
    assert_eq!(*reader.page(&mut kept, number(1), Some(said(&earlier))).expect("it is the child"), *earlier);
    // The page is freed and its number given to another, by the other store.
    writer.write(number(1), &later).expect("it was given out");
    assert_eq!(*reader.page(&mut kept, number(1), Some(said(&later))).expect("it is the child now"), *later);
    assert!(!reader.is_poisoned());
    // And the reader keeps the new one: it is not read from the file a third time.
    let reads = reader.file().0.borrow().asked(Call::CopyOut).0;
    reader.page(&mut kept, number(1), Some(said(&later))).expect("it is the child");
    assert_eq!(reader.file().0.borrow().asked(Call::CopyOut).0, reads);
    // A reader still told of the earlier page finds the file no longer has it, and that is damage to that read.
    assert_eq!(
        reader.page(&mut kept, number(1), Some(said(&earlier))).err(),
        Some(Error::NotTheChild { page: number(1) })
    );
}

#[test]
fn bytes_in_pages_of_their_own_are_read_as_written_and_end_in_zeros() {
    let mut store = made();
    let bytes: Vec<u8> = (0..2 * PAGE + 300).map(|at| (at % 251) as u8).collect();
    let first = store.take(3).expect("there is room");
    store.write_spilled(first, &bytes).expect("three pages hold them");
    let mut all = vec![0xEE; 3 * PAGE];
    store.read_spilled(first, 0, &mut all).expect("they lie within what was given out");
    assert_eq!(all[..bytes.len()], bytes[..]);
    assert!(all[bytes.len()..].iter().all(|byte| *byte == 0));
    let mut part = vec![0; 500];
    store.read_spilled(first, PAGE as u64 - 100, &mut part).expect("they lie within");
    assert_eq!(part, bytes[PAGE - 100..PAGE + 400]);
    assert_eq!(store.read_spilled(first, 3 * PAGE as u64, &mut [0]).err(), Some(Error::NoSuchPage(first)));
    assert_eq!(store.write_spilled(number(3), &bytes).err(), Some(Error::NoSuchPage(number(3))));
}

/// The most times running the system is let refuse a call before the test fails, and not for ever if a change makes
/// every call refused. The refusals are drawn by seed, one call in three: the most any seed here draws running is 8
/// for a call and 13 for making the store.
const TRIES: u32 = 64;

/// Ask `call` of the store until the system does it, counting the times it would not, and holding the store to
/// being as it was each time.
fn until_done<T>(
    store: &mut Store<Sim>,
    refusals: &mut u32,
    mut call: impl FnMut(&mut Store<Sim>) -> Result<T, Error>,
) -> Result<T, Error> {
    for _ in 0..TRIES {
        let before = (store.end(), store.file().len());
        match call(store) {
            Err(Error::System(Fault::Io(_) | Fault::Full)) => {
                *refusals += 1;
                assert_eq!((store.end(), store.file().len()), before, "a refused call changed something");
            }
            answered => return answered,
        }
    }
    panic!("the system refused a call {TRIES} times running")
}

/// Every kind of call refused one time in three, by a seed, over calls drawn from the same seed. A call the
/// system refuses answers so and may be made again; made again until it is done, the store answers exactly as
/// one over a system that refuses nothing, and the two files end the same.
#[test]
fn a_call_the_system_refuses_has_changed_nothing_and_may_be_made_again() {
    for seed in 1..=50u64 {
        // Making the database is itself calls that may be refused. It is made in an empty file each time, with
        // the refusals drawn from further along, until it is made.
        let mut tries = 0;
        let mut refused = loop {
            assert!(tries < u64::from(TRIES), "seed {seed}: making the store was refused {TRIES} times running");
            let refusing = Refusing::every_call(seed + 1000 * tries, 3);
            match Store::create(Sim::refusing(refusing), PAGE as u32, WHICH) {
                Ok(store) => break store,
                Err(Error::System(_)) => tries += 1,
                Err(other) => panic!("seed {seed}: {other:?}"),
            }
        };
        let mut plain = made();
        let (mut kept, mut kept_plain) = (Kept::new(2), Kept::new(2));
        let mut drawn = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut below = |bound: u64| {
            drawn ^= drawn << 13;
            drawn ^= drawn >> 7;
            drawn ^= drawn << 17;
            (drawn >> 11) % bound
        };
        let mut written: Vec<u64> = Vec::new();
        let mut refusals = 0;
        for step in 0..200u32 {
            let said = format!("seed {seed}, step {step}");
            match below(4) {
                0 => {
                    let pages = 1 + below(12);
                    let answered = until_done(&mut refused, &mut refusals, |store| store.take(pages));
                    assert_eq!(answered, plain.take(pages), "{said}: a run given out");
                }
                1 if plain.end() > 1 => {
                    let page = 1 + below(plain.end() - 1);
                    let bytes = leaf(page, Seq::new(1, step));
                    let answered = until_done(&mut refused, &mut refusals, |store| store.write(number(page), &bytes));
                    assert_eq!(answered, plain.write(number(page), &bytes), "{said}: a page written");
                    written.push(page);
                }
                2 if !written.is_empty() => {
                    let page = written[below(written.len() as u64) as usize];
                    let read = |store: &mut Store<Sim>, kept: &mut Kept| store.page(kept, number(page), None);
                    let answered = until_done(&mut refused, &mut refusals, |store| read(store, &mut kept));
                    assert_eq!(answered, read(&mut plain, &mut kept_plain), "{said}: a page read");
                }
                3 => {
                    let answered = until_done(&mut refused, &mut refusals, |store| store.sync());
                    assert_eq!(answered, plain.sync(), "{said}: a sync");
                }
                _ => {}
            }
        }
        assert!(!refused.is_poisoned(), "seed {seed}: a refusal is not damage");
        assert!(refused.file().bytes() == plain.file().bytes(), "seed {seed}: the files at the end");
        assert!(refusals > 20, "seed {seed}: {refusals} refusals");
    }
}

#[test]
fn bytes_that_fill_less_than_a_page_are_one_write_and_no_write_is_of_nothing() {
    let mut store = made();
    let first = store.take(3).expect("there is room");
    for len in [1, PAGE - 1, PAGE, PAGE + 1, 3 * PAGE] {
        store.file_mut().forget_log();
        store.write_spilled(first, &vec![7; len]).expect("three pages hold them");
        let writes: Vec<_> = store.file().log().into_iter().filter(|(asked, _)| asked.call() == Call::Write).collect();
        assert_eq!(writes.len(), usize::from(len >= PAGE) + usize::from(len % PAGE > 0), "{len} bytes");
    }
}

#[test]
fn bytes_are_held_only_as_far_as_pages_were_given_out() {
    let mut store = made();
    let first = store.take(3).expect("there is room");
    let page = PAGE as u64;
    for held in [0, 1, page, 2 * page + 1, 3 * page] {
        assert_eq!(store.holds(first, held), Ok(()), "{held} bytes");
    }
    // A page past them, a length no file has, and a length that would wrap: each is no page of the file.
    for not in [3 * page + 1, 1 << 40, u64::MAX] {
        assert_eq!(store.holds(first, not), Err(Error::NoSuchPage(first)), "{not} bytes");
    }
    assert_eq!(store.holds(number(4), 1), Err(Error::NoSuchPage(number(4))));
    assert!(!store.is_poisoned());
}

/// A page number used again is held to its checksum again: a reader that kept and believed the earlier page
/// finds the later one damaged if it is, and is not given it on the word of its header alone.
#[test]
fn a_number_used_again_for_a_page_that_is_not_whole_is_damage_to_one_that_believed_the_earlier() {
    let file = Shared(Rc::new(RefCell::new(Sim::new())));
    let mut writer = Store::create(file.clone(), PAGE as u32, WHICH).expect("an empty file takes a database");
    writer.take(1).expect("there is room");
    let (earlier, later) = (leaf(1, Seq::new(1, 1)), leaf(1, Seq::new(1, 2)));
    writer.write(number(1), &earlier).expect("it was given out");
    let reader = Store::open(file).expect("it is a database");
    let mut kept = Kept::new(8);
    assert!(reader.page(&mut kept, number(1), Some(said(&earlier))).is_ok());
    // The later page reaches the file with a byte of it wrong, its header and the checksum it carries as they
    // should be.
    let mut torn = later.clone();
    torn[PAGE - 3] ^= 1;
    writer.write(number(1), &torn).expect("it was given out");
    assert!(matches!(reader.page(&mut kept, number(1), Some(said(&later))), Err(Error::Damaged { .. })));
    assert!(reader.is_poisoned());
}

/// Believing one page says nothing of another: a page that is not whole is damage the first time it is read,
/// whichever pages were read and believed before it.
#[test]
fn a_page_believed_does_not_make_another_believed() {
    for damaged in [2, 63, 64, 65, 66, 127, 128, 129] {
        let mut store = made();
        store.take(130).expect("there is room");
        for page in [1, damaged] {
            store.write(number(page), &leaf(page, Seq::new(1, 1))).expect("it was given out");
        }
        let mut kept = Kept::new(0);
        // Believed, and read again for nothing kept: twice, so that a bit set for it is used.
        assert!(store.page(&mut kept, number(1), None).is_ok() && store.page(&mut kept, number(1), None).is_ok());
        let at = damaged * PAGE as u64 + PAGE as u64 - 3;
        let mut byte = [0];
        store.file().copy_out(at, &mut byte).expect("it is in the file");
        store.file_mut().write(at, &[byte[0] ^ 1]).expect("it is in the file");
        assert!(matches!(store.page(&mut kept, number(damaged), None), Err(Error::Damaged { .. })), "page {damaged}");
    }
}

/// A page is the child only if it carries both the checksum and the stamp: one of the same stamp and other
/// bytes is not.
#[test]
fn a_page_of_the_same_stamp_and_other_bytes_is_not_the_child() {
    let mut store = made();
    store.take(2).expect("there is room");
    let (one, other) = (leaf(1, Seq::new(1, 1)), leaf(2, Seq::new(1, 1)));
    store.write(number(1), &one).expect("it was given out");
    let mut kept = Kept::new(8);
    assert_eq!(
        store.page(&mut kept, number(1), Some(said(&other))).err(),
        Some(Error::NotTheChild { page: number(1) })
    );
}

/// The file grows when a page is given that it has no room for, and not a page before.
#[test]
fn the_file_grows_when_it_has_no_room_and_not_before() {
    let mut store = made();
    let len = store.file().len();
    let room = len / PAGE as u64;
    // Every page there is room for but the first, which is the file's own.
    let grown = store.file().asked(Call::Grow).0;
    store.take(room - 1).expect("there is room");
    assert_eq!((store.end(), store.file().len()), (room, len));
    assert_eq!(store.file().asked(Call::Grow).0, grown, "the system was asked to grow a file that had room");
    store.take(1).expect("the file grows");
    assert!(store.file().len() > len);
    assert_eq!(store.file().asked(Call::Grow).0, grown + 1);
}

#[test]
fn a_file_is_empty_when_it_has_no_bytes_and_a_fault_says_what_it_is() {
    let mut file = Sim::new();
    assert!(file.is_empty() && file.len() == 0);
    file.grow(1).expect("it grows");
    assert!(!file.is_empty());
    let faults = [
        Fault::PastTheEnd { at: 5, len: 4, file: 8 },
        Fault::Shrinks { len: 1, file: 8 },
        Fault::Full,
        Fault::Io(5),
        Fault::Words { asked: 64, has: 32 },
    ];
    let said: Vec<String> = faults.iter().map(ToString::to_string).collect();
    assert!(said.iter().all(|said| said.len() > 10), "{said:?}");
    assert!(
        said[0].contains('5') && said[0].contains('4') && said[0].contains('8') && said[3].contains('5'),
        "{said:?}"
    );
    assert!(said[4].contains("64") && said[4].contains("32"), "{said:?}");
    assert_eq!(said.iter().collect::<std::collections::BTreeSet<_>>().len(), 5, "{said:?}");
}

/// A file that is lent is the lender's file in every call, a sync among them.
#[test]
fn a_file_lent_is_synced_when_the_borrower_syncs() {
    let mut file = Sim::new();
    file.grow(8).expect("it grows");
    let synced = file.asked(Call::Sync).0;
    {
        let mut lent: &mut Sim = &mut file;
        File::sync(&mut lent).expect("it is synced");
    }
    assert_eq!(file.asked(Call::Sync).0, synced + 1);
}

/// A store that was just made has room for the pages its file holds, however long the file was.
#[test]
fn a_store_made_has_room_for_the_pages_its_file_holds() {
    assert_eq!(made().room(), GROWS_BY);
    let mut long = Sim::new();
    long.grow(100 * PAGE as u64).expect("it grows");
    let store = Store::create(long, PAGE as u32, WHICH).expect("it holds no database yet");
    assert_eq!(store.room(), 100);
}

/// A file another process grew by a chunk is not grown again for pages up to its end: the system is not asked.
#[test]
fn a_file_grown_to_an_end_by_another_is_not_grown_again_for_it() {
    let mut store = made();
    let end = 2 * GROWS_BY;
    store.file_mut().grow(end * PAGE as u64).expect("it grows");
    let grown = store.file().asked(Call::Grow).0;
    assert_eq!(store.room_for(end), Ok(()));
    assert_eq!((store.room(), store.file().len()), (end, end * PAGE as u64));
    assert_eq!(store.file().asked(Call::Grow).0, grown, "the system was asked to grow a file that had room");
}

/// What is counted as read is each page copied out of the file since the store was opened, and not a page taken
/// from what a reader kept.
#[test]
fn a_page_read_from_the_file_is_counted_and_one_kept_is_not() {
    let mut store = made();
    store.take(2).expect("there is room");
    for page in 1..3 {
        store.write(number(page), &leaf(page, Seq::NONE)).expect("it was given out");
    }
    assert_eq!(store.pages_read(), 0);
    let mut kept = Kept::new(2);
    store.page(&mut kept, number(1), None).expect("it is there");
    assert_eq!(store.pages_read(), 1);
    store.page(&mut kept, number(1), None).expect("it is kept");
    assert_eq!(store.pages_read(), 1);
    store.page(&mut kept, number(2), None).expect("it is there");
    store.page(&mut Kept::new(1), number(1), None).expect("it is there");
    assert_eq!(store.pages_read(), 3);
}

/// A simulated file of a system that does not sync, design.md's `test_no_sync`.
struct NotSyncing(Sim);

impl File for NotSyncing {
    fn len(&self) -> u64 {
        self.0.len()
    }

    fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
        self.0.copy_out(at, into)
    }

    fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
        self.0.write(at, bytes)
    }

    fn grow(&mut self, len: u64) -> Result<(), Fault> {
        self.0.grow(len)
    }

    fn sync(&mut self) -> Result<(), Fault> {
        Ok(())
    }

    fn syncs(&self) -> bool {
        false
    }
}

/// A database is made as the file it is made in says it syncs, the file given or lent: a file of a system that
/// syncs, as a file is unless it says otherwise, and one of a system that does not, each says so in its header.
#[test]
fn a_database_s_header_says_whether_the_file_it_was_made_in_syncs() {
    let syncs = |file: &Sim| Header::from_bytes(&file.bytes()[..Header::BYTES]).map(Header::syncs);
    assert_eq!(syncs(made().file()), Ok(true), "given");
    let mut lent = Sim::new();
    Store::create(&mut lent, PAGE as u32, WHICH).expect("an empty file takes a database");
    assert_eq!(syncs(&lent), Ok(true), "lent");
    let given = Store::create(NotSyncing(Sim::new()), PAGE as u32, WHICH).expect("an empty file takes a database");
    assert_eq!(syncs(&given.file().0), Ok(false), "given, of a system that does not sync");
    let mut lent = NotSyncing(Sim::new());
    Store::create(&mut lent, PAGE as u32, WHICH).expect("an empty file takes a database");
    assert_eq!(syncs(&lent.0), Ok(false), "lent, of a system that does not sync");
}

/// A store kept quiet is written nothing: a check that is to look and not act would otherwise act, and a build that
/// checks itself would ask the system for more than one that does not.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "nothing is written to a store kept quiet")]
fn nothing_is_written_to_a_store_kept_quiet() {
    let mut store = made();
    store.take(1).expect("there is room");
    let _quiet = store.quiet();
    let _ = store.write(number(1), &leaf(1, Seq::new(1, 2)));
}

/// Nor is a page taken for it, which would grow the file.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "nothing is written to a store kept quiet")]
fn no_page_is_taken_for_a_store_kept_quiet() {
    let mut store = made();
    let _quiet = store.quiet();
    let _ = store.take(1);
}

/// A file that takes its sums as the format does, with `off` put into each, and counts them.
struct Summing {
    file: Sim,
    off: u32,
    sums: std::cell::Cell<u64>,
}

impl File for Summing {
    fn len(&self) -> u64 {
        self.file.len()
    }

    fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
        self.file.copy_out(at, into)
    }

    fn crc32c(&self, before: u32, input: &[u8]) -> u32 {
        self.sums.set(self.sums.get() + 1);
        hardwood_kernel::hash::crc32c(before, input) ^ self.off
    }

    fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
        self.file.write(at, bytes)
    }

    fn grow(&mut self, len: u64) -> Result<(), Fault> {
        self.file.grow(len)
    }

    fn sync(&mut self) -> Result<(), Fault> {
        self.file.sync()
    }
}

/// A page read from the file is held to the sum the file takes, the first time it is read and again only where no
/// parent names what was summed: a system that has a faster way of taking it is what checks every page it reads, and
/// one whose sum is not the format's would find every page damaged.
#[test]
fn a_page_read_from_the_file_is_held_to_the_sum_the_file_takes() {
    let mut store = made();
    store.take(2).expect("there is room");
    store.write(number(1), &leaf(1, Seq::NONE)).expect("it was given out");
    store.write(number(2), &leaf(2, Seq::NONE)).expect("it was given out");
    let summing = |off: u32| Summing { file: store.file().clone(), off, sums: std::cell::Cell::new(0) };
    let reader = Store::open(summing(0)).expect("it is a database");
    let mut kept = Kept::new(8);
    assert_eq!(reader.page(&mut kept, number(1), None).ok().as_deref(), Some(&leaf(1, Seq::NONE)[..]));
    // A page's sum is taken in three: what is before the four bytes that carry it, them as zero, and the rest.
    assert_eq!(reader.file().sums.get(), 3);
    // What its parent would say of it: the checksum it carries, and its stamp.
    let named = |bytes: &[u8]| Some((u32::from_le_bytes(bytes[4..8].try_into().expect("four bytes")), Seq::NONE));
    assert!(reader.page(&mut kept, number(1), None).is_ok());
    assert!(reader.page(&mut Kept::new(8), number(1), named(&leaf(1, Seq::NONE))).is_ok());
    assert_eq!(reader.file().sums.get(), 3, "a page believed is not summed again where its parent names it");
    assert!(reader.page(&mut Kept::new(8), number(1), None).is_ok());
    assert_eq!(reader.file().sums.get(), 6, "a read no parent names is summed every time");
    assert!(reader.page(&mut kept, number(2), None).is_ok());
    assert_eq!(reader.file().sums.get(), 9);
    // So it is of a file lent to the store.
    let mut lent = summing(1);
    let wrong = Store::open(&mut lent).expect("it is a database");
    let damaged = wrong.page(&mut Kept::new(8), number(1), None).err();
    assert!(matches!(damaged, Some(Error::Damaged { why: Malformed::Checksum { .. }, .. })), "{damaged:?}");
    drop(wrong);
    assert_eq!(lent.sums.get(), 3);
}

/// What its parent would say of a page: the checksum it carries, and its stamp.
fn named(bytes: &[u8]) -> Option<Expected> {
    let header = page::Header::read(bytes).expect("a page has a header");
    Some((u32::from_le_bytes(bytes[4..8].try_into().expect("four bytes")), header.stamp))
}

/// A page written is summed again when it is next read, even written as it was: what is believed is the file, and a
/// write of the same page that went wrong would otherwise be answered unsummed to the read its parent names.
#[test]
fn a_page_written_is_summed_again_however_it_was_believed() {
    let mut store = made();
    store.take(1).expect("there is room");
    let bytes = leaf(1, Seq::new(1, 2));
    store.write(number(1), &bytes).expect("it was given out");
    let read = |store: &Store<Sim>| store.page(&mut Kept::new(8), number(1), named(&bytes)).map(|page| page.to_vec());
    assert_eq!(read(&store), Ok(bytes.clone()));
    let before = store.pages_read();
    store.write(number(1), &bytes).expect("it was given out");
    // Written wrong: its header as it was, its body not.
    let mut wrong = bytes.clone();
    wrong[PAGE - 1] ^= 1;
    store.file_mut().write(u64::from(PAGE as u32), &wrong).expect("it is written");
    assert!(matches!(read(&store), Err(Error::Damaged { .. })), "a page written is held to its checksum again");
    assert_eq!(store.pages_read(), before + 1);
}

/// A write the system refuses forgets what was believed of its page too: what lies there after a refusal is what the
/// file says, which is summed again when read.
#[test]
fn a_write_the_system_refuses_forgets_what_was_believed_of_its_page() {
    let mut store = made();
    store.take(1).expect("there is room");
    let bytes = leaf(1, Seq::new(1, 2));
    store.write(number(1), &bytes).expect("it was given out");
    let read = |store: &Store<Sim>| store.page(&mut Kept::new(8), number(1), named(&bytes)).map(|page| page.to_vec());
    assert_eq!(read(&store), Ok(bytes.clone()));
    store.file_mut().refuse_next(Call::Write);
    assert!(matches!(store.write(number(1), &bytes), Err(Error::System(_))), "the system refuses it");
    let mut wrong = bytes.clone();
    wrong[PAGE - 1] ^= 1;
    store.file_mut().write(u64::from(PAGE as u32), &wrong).expect("it is written");
    assert!(matches!(read(&store), Err(Error::Damaged { .. })), "a page a refused write was for is summed again");
}

/// Pages written whole in a run, as a big value's are, are forgotten as a tree's page written is: a page believed
/// and then written over by a run is held to its checksum again.
#[test]
fn a_page_written_over_by_a_run_is_summed_again_however_it_was_believed() {
    let mut store = made();
    store.take(2).expect("there is room");
    let bytes = leaf(2, Seq::new(1, 2));
    store.write(number(2), &bytes).expect("it was given out");
    let read = |store: &Store<Sim>| store.page(&mut Kept::new(8), number(2), named(&bytes)).map(|page| page.to_vec());
    assert_eq!(read(&store), Ok(bytes.clone()));
    // A run over pages 1 and 2 whose second page is the leaf as it was, then written wrong under its header.
    let mut run = vec![0; PAGE];
    run.extend_from_slice(&bytes);
    store.write_spilled(number(1), &run).expect("they were given out");
    let mut wrong = bytes.clone();
    wrong[PAGE - 1] ^= 1;
    store.file_mut().write(u64::from(PAGE as u32) * 2, &wrong).expect("it is written");
    assert!(matches!(read(&store), Err(Error::Damaged { .. })), "a page written in a run is held to its checksum");
}

/// A reading store answers a page the file no longer holds, cut short since its end was raised, as damage, which a
/// reader's check after it decides, and poisons nothing.
#[test]
fn a_reading_store_answers_a_page_cut_off_the_file_as_damage_and_poisons_nothing() {
    let mut store = made();
    store.take(3).expect("there is room");
    for page in 1..=3 {
        store.write(number(page), &leaf(page, Seq::new(1, 2))).expect("it was given out");
    }
    let mut reading = Store::reading(store.file().clone()).expect("it is a database");
    assert!(reading.page(&mut Kept::new(8), number(3), None).is_ok());
    reading.file_mut().cut(3 * u64::from(PAGE as u32)).expect("it is cut");
    let cut = reading.page(&mut Kept::new(8), number(3), None).err();
    assert_eq!(cut, Some(Error::Damaged { page: number(3), why: Malformed::OutOfPage }));
    assert!(!reading.is_poisoned());
    assert!(reading.page(&mut Kept::new(8), number(2), None).is_ok());
}

/// A file in memory that counts how many times its length is asked.
struct Measured {
    sim: Sim,
    asked: std::cell::Cell<u64>,
}

impl File for Measured {
    fn len(&self) -> u64 {
        self.asked.set(self.asked.get() + 1);
        self.sim.len()
    }

    fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
        self.sim.copy_out(at, into)
    }

    fn crc32c(&self, before: u32, input: &[u8]) -> u32 {
        self.sim.crc32c(before, input)
    }

    fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
        self.sim.write(at, bytes)
    }

    fn grow(&mut self, len: u64) -> Result<(), Fault> {
        self.sim.grow(len)
    }

    fn sync(&mut self) -> Result<(), Fault> {
        self.sim.sync()
    }

    fn syncs(&self) -> bool {
        self.sim.syncs()
    }
}

/// A reading store over a file of a header and three leaves, its length counted.
fn reading_three() -> Store<Measured> {
    let mut store = made();
    store.take(3).expect("there is room");
    for page in 1..=3 {
        store.write(number(page), &leaf(page, Seq::new(1, 2))).expect("it was given out");
    }
    let mut sim = store.file().clone();
    sim.cut(4 * PAGE as u64).expect("it is cut to what was written");
    Store::reading(Measured { sim, asked: std::cell::Cell::new(0) }).expect("it is a database")
}

/// A reading store measures the file only when a read passes the end it knows: one of the last page it knows of asks
/// the system nothing more.
#[test]
fn a_reading_store_measures_the_file_only_when_a_read_passes_the_end_it_knows() {
    let reading = reading_three();
    assert_eq!(reading.end(), 4);
    let asked = reading.file().asked.get();
    assert!(reading.page(&mut Kept::new(8), number(3), None).is_ok());
    assert!(reading.page(&mut Kept::new(8), number(1), None).is_ok());
    assert_eq!(reading.file().asked.get(), asked, "a read within the end known measures nothing");
    assert_eq!(reading.page(&mut Kept::new(8), number(4), None).err(), Some(Error::NoSuchPage(number(4))));
    assert_eq!(reading.file().asked.get(), asked + 1, "one past it measures the file once");
}

/// A reading store asked for a page past the end of the file, measured, answers that there is no such page: it is
/// not read, and is not damage.
#[test]
fn a_reading_store_asked_for_a_page_past_the_file_answers_there_is_none() {
    let reading = reading_three();
    for page in [4, 5, 9, 4096] {
        let past = reading.page(&mut Kept::new(8), number(page), None).err();
        assert_eq!(past, Some(Error::NoSuchPage(number(page))), "page {page}");
    }
    assert_eq!(reading.end(), 4, "the end is the file's");
    assert!(!reading.is_poisoned());
}

/// What was held of a page's structure is held of the bytes that were summed, and of no others (R3). It is said only
/// of a page believed as its parent has it; it is not said of a page nothing is believed of, or of one believed to
/// be another; a page written again at the number is held to nothing until it is summed and held again; and a store
/// told to forget believes no structure either.
#[test]
fn a_page_s_structure_is_held_only_of_the_bytes_that_were_summed() {
    let mut store = made();
    let mut kept = Kept::new(4);
    assert_eq!(store.take(3), Ok(number(1)));
    let (first, second) = (leaf(1, Seq::new(1, 1)), leaf(1, Seq::new(1, 2)));
    let other = leaf(2, Seq::new(1, 1));
    store.write(number(1), &first).expect("it was given out");
    store.write(number(2), &other).expect("it was given out");
    // Nothing is believed of it yet, so nothing is said of its structure.
    store.hold_structure(number(1), said(&first));
    assert!(!store.structure_held(number(1), said(&first)), "held of a page not summed");
    assert_eq!(store.structures_held(), 0);
    store.page(&mut kept, number(1), Some(said(&first))).expect("it is the child");
    store.page(&mut kept, number(2), Some(said(&other))).expect("it is the child");
    assert!(!store.structure_held(number(1), said(&first)), "held before it was said");
    // Said of a page believed to be another, nothing is held: of that page or of this.
    store.hold_structure(number(1), said(&second));
    assert!(!store.structure_held(number(1), said(&second)) && !store.structure_held(number(1), said(&first)));
    store.hold_structure(number(1), said(&first));
    assert!(store.structure_held(number(1), said(&first)));
    assert!(!store.structure_held(number(1), said(&second)), "held of a page it is not");
    assert!(!store.structure_held(number(2), said(&other)), "held of the page beside it");
    assert_eq!(store.structures_held(), 1);
    // Written again at the number, it is another page: summed again, and its structure not yet held.
    store.write(number(1), &second).expect("it was given out");
    assert!(!store.structure_held(number(1), said(&first)) && !store.structure_held(number(1), said(&second)));
    let mut fresh = Kept::new(4);
    store.page(&mut fresh, number(1), Some(said(&second))).expect("it is the child");
    assert!(!store.structure_held(number(1), said(&second)), "held of bytes summed since it was said");
    store.hold_structure(number(1), said(&second));
    assert!(store.structure_held(number(1), said(&second)));
    store.forget();
    assert!(!store.structure_held(number(1), said(&second)), "held by a store that believes nothing");
}

/// A part of a page is the page's bytes there, copied without the page being read: no page is counted, and the
/// bytes are, as a whole page's are when it is read. A page past the end is no page, a reading store answers a
/// part of a page cut off the file as damage and is not poisoned, and a poisoned store gives no part.
#[test]
fn a_part_of_a_page_is_its_bytes_there_and_they_are_counted() {
    let mut store = made();
    store.take(3).expect("there is room");
    for page in 1..=3 {
        store.write(number(page), &leaf(page, Seq::new(1, 2))).expect("it was given out");
    }
    let bytes = leaf(2, Seq::new(1, 2));
    let (pages, copied) = (store.pages_read(), store.bytes_copied());
    let (mut first, mut last) = ([0; 40], [0; 24]);
    store.part(number(2), 0, &mut first).expect("it is a page");
    store.part(number(2), PAGE - 24, &mut last).expect("it is a page");
    assert_eq!((first.as_slice(), last.as_slice()), (&bytes[..40], &bytes[PAGE - 24..]));
    assert_ne!(last, [0; 24], "the leaf's cell lies at the page's end");
    assert_eq!((store.pages_read() - pages, store.bytes_copied() - copied), (0, 64));
    assert!(store.page(&mut Kept::new(8), number(2), None).is_ok());
    assert_eq!((store.pages_read() - pages, store.bytes_copied() - copied), (1, 64 + PAGE as u64));
    assert_eq!(store.part(number(4), 0, &mut first).err(), Some(Error::NoSuchPage(number(4))));

    let mut reading = Store::reading(store.file().clone()).expect("it is a database");
    assert!(reading.part(number(3), 8, &mut first).is_ok());
    reading.file_mut().cut(3 * u64::from(PAGE as u32)).expect("it is cut");
    let cut = reading.part(number(3), 8, &mut first).err();
    assert_eq!(cut, Some(Error::Damaged { page: number(3), why: Malformed::OutOfPage }));
    assert!(!reading.is_poisoned());
    assert!(reading.part(number(2), 8, &mut first).is_ok());

    let later = leaf(1, Seq::new(1, 3));
    assert!(store.page(&mut Kept::new(8), number(1), Some(said(&later))).is_err());
    assert!(store.is_poisoned());
    assert_eq!(store.part(number(2), 0, &mut first).err(), Some(Error::Poisoned));
}

/// A part that runs past its page's end is not asked for.
#[test]
#[should_panic(expected = "are past a page")]
fn a_part_past_its_page_s_end_is_not_asked_for() {
    let mut store = made();
    store.take(2).expect("there is room");
    let _ = store.part(number(1), PAGE - 8, &mut [0; 9]);
}
