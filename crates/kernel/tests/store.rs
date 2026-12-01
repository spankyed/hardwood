//! The page store over the simulated file: what it gives is what was written, what it believes it has checked,
//! and a call the system refuses has changed nothing.

use std::rc::Rc;

use hardwood_format::leaf::{Cell, Part, Writer};
use hardwood_format::page;
use hardwood_format::seq::Seq;
use hardwood_format::{Malformed, PageNumber};
use hardwood_kernel::store::{Error, GROWS_BY, Store};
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

fn made(keeps: usize) -> Store<Sim> {
    Store::create(Sim::new(), PAGE as u32, WHICH, keeps).expect("an empty file takes a database")
}

fn number(page: u64) -> PageNumber {
    PageNumber::new(page).expect("it is within 48 bits")
}

#[test]
fn a_database_is_made_in_an_empty_file_and_opened_as_what_was_made() {
    let store = made(8);
    assert_eq!((store.page_size(), store.database(), store.end()), (PAGE, WHICH, 1));
    let file = store.file().clone();
    assert_eq!(file.len(), GROWS_BY * PAGE as u64);
    assert!(file.bytes()[36..].iter().all(|byte| *byte == 0));
    let again = Store::open(file.clone(), 8).expect("it is a database");
    assert_eq!((again.page_size(), again.database(), again.end()), (PAGE, WHICH, GROWS_BY));
    assert_eq!(Store::create(file, PAGE as u32, WHICH, 8).err(), Some(Error::NotEmpty));
    let size = Store::create(Sim::new(), 5000, WHICH, 8).err();
    assert_eq!(size, Some(Error::NotADatabase(Malformed::PageSize(5000))));
}

#[test]
fn what_is_not_a_database_is_refused_for_what_it_is() {
    let empty = Store::open(Sim::new(), 8).err();
    assert_eq!(empty, Some(Error::NotADatabase(Malformed::TooShort { needs: 36, has: 0 })));
    let mut other = Sim::new();
    other.grow(PAGE as u64).expect("it grows");
    assert_eq!(Store::open(other, 8).err(), Some(Error::NotADatabase(Malformed::NotADataFile)));
    let mut ragged = made(8).file().clone();
    ragged.grow(GROWS_BY * PAGE as u64 + 1).expect("it grows");
    let ragged = Store::open(ragged, 8).err();
    assert_eq!(ragged, Some(Error::Ragged { file: GROWS_BY * PAGE as u64 + 1, page: PAGE as u32 }));
}

#[test]
fn pages_are_given_in_runs_from_the_end_and_read_as_they_were_written() {
    let mut store = made(4);
    assert_eq!(store.take(3), Ok(number(1)));
    assert_eq!(store.take(2), Ok(number(4)));
    assert_eq!(store.end(), 6);
    for page in 1..6 {
        store.write(number(page), &leaf(page, Seq::new(1, page as u32))).expect("it was given out");
    }
    for page in (1..6).rev() {
        assert_eq!(*store.page(number(page), None).expect("it was written"), *leaf(page, Seq::new(1, page as u32)));
    }
    // The file's first page is no tree's, and neither is one never given out.
    for page in [0, 6, 1 << 40] {
        assert_eq!(store.page(number(page), None).err(), Some(Error::NoSuchPage(number(page))));
        assert_eq!(store.write(number(page), &leaf(page, Seq::NONE)).err(), Some(Error::NoSuchPage(number(page))));
    }
    assert_eq!(store.write(number(1), &[0; 100]).err(), Some(Error::NotAPage(100)));
    // A run past what the file has room for grows it, a chunk at a time.
    assert_eq!(store.take(GROWS_BY), Ok(number(6)));
    assert_eq!(store.file().len(), 2 * GROWS_BY * PAGE as u64);
}

/// A page is read from the file once while it is kept, and checked once however often it is read after.
#[test]
fn a_page_is_kept_and_is_believed_once() {
    let mut store = made(2);
    store.take(3).expect("there is room");
    for page in 1..4 {
        store.write(number(page), &leaf(page, Seq::NONE)).expect("it was given out");
    }
    let reads = |store: &Store<Sim>| store.file().asked(Call::CopyOut).0;
    // Two are kept, and the first written is the one that went.
    let before = reads(&store);
    let held = store.page(number(3), None).expect("it is there");
    store.page(number(2), None).expect("it is there");
    assert_eq!(reads(&store), before);
    store.page(number(1), None).expect("it is there");
    assert_eq!(reads(&store), before + 1);
    // What was handed out stays whole in the hand that has it, whatever the store keeps.
    store.page(number(2), None).expect("it is there");
    assert_eq!(*held, *leaf(3, Seq::NONE));
    assert!(Rc::strong_count(&held) >= 1);
}

#[test]
fn a_page_that_is_not_whole_poisons_the_store_and_is_no_panic() {
    let mut store = made(8);
    store.take(2).expect("there is room");
    store.write(number(1), &leaf(1, Seq::NONE)).expect("it was given out");
    store.write(number(2), &leaf(2, Seq::NONE)).expect("it was given out");
    // The file as another session finds it, with one bit of the second page changed.
    let mut file = store.file().clone();
    let mut bit = [0];
    file.copy_out(2 * PAGE as u64 + 100, &mut bit).expect("it is there");
    file.write(2 * PAGE as u64 + 100, &[bit[0] ^ 1]).expect("it is there");
    let mut store = Store::open(file, 8).expect("it is a database");
    assert!(store.page(number(1), None).is_ok());
    let damaged = store.page(number(2), None).err();
    assert!(matches!(damaged, Some(Error::Damaged { page, why: Malformed::Checksum { .. } }) if page == number(2)));
    assert!(store.is_poisoned());
    assert_eq!(store.page(number(1), None).err(), Some(Error::Poisoned));
    assert_eq!(store.take(1).err(), Some(Error::Poisoned));
    assert_eq!(store.write(number(1), &leaf(1, Seq::NONE)).err(), Some(Error::Poisoned));
    assert_eq!(store.sync().err(), Some(Error::Poisoned));
}

/// A page left at its earlier content is whole. What its parent says of it is what tells it.
#[test]
fn a_whole_page_that_is_not_what_its_parent_has_poisons_the_store() {
    let (earlier, later) = (leaf(1, Seq::new(1, 1)), leaf(1, Seq::new(1, 2)));
    let said =
        |bytes: &[u8]| (page::checksum(bytes).expect("it is a page"), page::Header::read(bytes).expect("it is").stamp);
    let mut store = made(8);
    store.take(1).expect("there is room");
    store.write(number(1), &earlier).expect("it was given out");
    assert!(store.page(number(1), Some(said(&earlier))).is_ok());
    assert_eq!(store.page(number(1), Some(said(&later))).err(), Some(Error::NotTheChild { page: number(1) }));
    assert_eq!(store.page(number(1), None).err(), Some(Error::Poisoned));
}

#[test]
fn bytes_in_pages_of_their_own_are_read_as_written_and_end_in_zeros() {
    let mut store = made(8);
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

/// Ask `call` of the store until the system does it, counting the times it would not, and holding the store to
/// being as it was each time.
fn until_done<T>(
    store: &mut Store<Sim>,
    refusals: &mut u32,
    call: impl Fn(&mut Store<Sim>) -> Result<T, Error>,
) -> Result<T, Error> {
    loop {
        let before = (store.end(), store.file().len());
        match call(store) {
            Err(Error::System(Fault::Io(_) | Fault::Full)) => {
                *refusals += 1;
                assert_eq!((store.end(), store.file().len()), before, "a refused call changed something");
            }
            answered => return answered,
        }
    }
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
            let refusing = Refusing::every_call(seed + 1000 * tries, 3);
            match Store::create(Sim::refusing(refusing), PAGE as u32, WHICH, 2) {
                Ok(store) => break store,
                Err(Error::System(_)) => tries += 1,
                Err(other) => panic!("seed {seed}: {other:?}"),
            }
        };
        let mut plain = made(2);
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
                    let answered = until_done(&mut refused, &mut refusals, |store| store.page(number(page), None));
                    assert_eq!(answered, plain.page(number(page), None), "{said}: a page read");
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
