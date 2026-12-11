//! An append writes what it adds, a copy of the value's last page and a head, and the runs it merges; what the value lay in
//! before stays where it lies; and the value reads as its bytes, at every commit, whatever its length and the lengths
//! appended.

use std::collections::BTreeSet;
use std::ops::Bound;

use hardwood_format::hash::Blake3;
use hardwood_format::head::{Head, Run};
use hardwood_format::page;
use hardwood_kernel::system::File;
use hardwood_kernel::tree::{At, Db, Error, LIFTED, lift};
use hardwood_sim::Sim;

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: usize = 4096;
const ALL: (Bound<Vec<u8>>, Bound<Vec<u8>>) = (Bound::Unbounded, Bound::Unbounded);

fn made() -> Db<Sim> {
    Db::create(Sim::new(), PAGE as u32, WHICH).expect("an empty file takes a database")
}

/// Bytes no others are: what is appended at the `n`th time, `len` of them.
fn bytes(n: usize, len: usize) -> Vec<u8> {
    (0..len).map(|at| (at / 251) as u8 ^ (at % 251) as u8 ^ (n as u8).wrapping_mul(37) ^ (n >> 8) as u8).collect()
}

fn commit(db: &mut Db<Sim>, write: impl FnOnce(&mut Db<Sim>)) {
    db.begin().expect("no write is open");
    write(db);
    db.commit().expect("it is committed");
}

fn append(db: &mut Db<Sim>, key: &[u8], bytes: &[u8]) -> bool {
    db.append(b"t", key, bytes).expect("a write is open")
}

/// The head of a value as it is now: the one page of the file that is a whole head of its length and hash, which no
/// other is, since an append makes a value longer.
fn head(db: &Db<Sim>, value: &[u8]) -> (u64, Vec<Run>) {
    let file = db.store().file().bytes();
    let hash = Blake3::of(value);
    let heads: Vec<(u64, Vec<Run>)> = (1..file.len() / PAGE)
        .filter_map(|page| {
            let head = Head::read(&file[page * PAGE..(page + 1) * PAGE]).ok()?;
            ((head.len(), head.hash()) == (value.len() as u64, hash)).then(|| (page as u64, head.runs().collect()))
        })
        .collect();
    assert_eq!(heads.len(), 1, "a value of {} bytes has one head", value.len());
    heads.into_iter().next().expect("there is one")
}

fn pages_of(runs: &[Run]) -> BTreeSet<u64> {
    runs.iter().flat_map(|run| run.page.get()..run.page.get() + run.pages).collect()
}

fn sum(db: &mut Db<Sim>) -> u128 {
    let rows = db.scan(At::Newest, b"t", &ALL, false, usize::MAX).expect("it is read");
    rows.iter().fold(0, |sum, (key, value)| sum.wrapping_add(lift(key, value)))
}

/// A value of a megabyte put whole, then streamed onto as a reply is, a few hundred bytes a commit, with a few pages now and
/// then: the megabyte is never written again, each append writes a page or two and a head and now and then a run it
/// merges, what it writes over them all is a few times what it adds, and the value lies in about a run for each doubling.
#[test]
fn an_append_writes_what_it_adds_and_the_value_s_last_page_however_long_the_value_is() {
    let mut db = made();
    let mut value = bytes(0, 256 * PAGE + 300);
    commit(&mut db, |db| db.put(b"t", b"v", &value).map(|_| ()).expect("a write is open"));
    let first = {
        let file = db.store().file().bytes();
        (1..file.len() / PAGE).find(|page| file[page * PAGE..].starts_with(&value[..PAGE])).expect("it lies somewhere")
    };
    let (mut written, mut added, mut most, mut small) = (0u64, 0u64, 0u64, 0u64);
    let mut was: BTreeSet<u64> = BTreeSet::new();
    for n in 1..=600 {
        let len = if n % 50 == 0 { 3 * PAGE + n } else { 1 + n * 7 % 400 };
        let more = bytes(n, len);
        commit(&mut db, |db| assert!(append(db, b"v", &more)));
        value.extend_from_slice(&more);
        let (at, runs) = head(&db, &value);
        // The megabyte lies where it was put, and is the first run.
        assert_eq!((runs[0].page.get(), runs[0].pages), (first as u64, 256), "append {n}");
        let pages = pages_of(&runs);
        let wrote = pages.difference(&was).count() as u64 + 1;
        if n > 1 {
            written += wrote;
            added += len as u64;
            most = most.max(wrote);
            small += u64::from(len < 400 && wrote <= 2);
        }
        was = pages;
        assert!(!was.contains(&at));
        // Each run after the first is more than twice the next, counting the whole pages of the last.
        let mut rest: Vec<u64> = runs[1..].iter().map(|run| run.pages).collect();
        if let Some(last) = rest.last_mut() {
            *last -= u64::from(!value.len().is_multiple_of(PAGE));
        }
        assert!(rest.windows(2).all(|two| two[0] > 2 * two[1]), "append {n}: runs {rest:?}");
        assert!(runs.len() <= 3 + value.len().div_ceil(PAGE).ilog2() as usize, "append {n}: {} runs", runs.len());
        assert_eq!(db.get(At::Newest, b"t", b"v").expect("it is read"), Some(value.clone()), "append {n}");
    }
    assert_eq!(db.content_hash(At::Newest, b"t").expect("it is read"), sum(&mut db));
    // A page and a head an append, what is added, and runs merged, each page of which is copied again only as its run
    // grows by half: a few times what is added, and nothing like the megabyte.
    let pages_added = added.div_ceil(PAGE as u64);
    let merged = written - 2 * 599 - pages_added;
    assert!(
        merged <= 2 * pages_added * u64::from(pages_added.ilog2()),
        "{written} pages written for {pages_added} added over 599 appends"
    );
    assert!(small > 500, "{small} small appends wrote a page and a head");
    eprintln!("appends: {written} pages written for {pages_added} added over 599 appends, {most} at most");
}

/// Appended to from every start and by every length about a chunk and a page, in one write and over several, a value reads
/// as its bytes, and the tree's hash is its rows'.
#[test]
fn a_value_appended_to_reads_as_its_bytes_from_any_start() {
    let lengths = [0, 1, 100, LIFTED, LIFTED + 1, 1023, 1024, 1025, 3072, 4095, 4096, 4097, 8192, 9000, 3 * 4096];
    let more = [1, 1023, 1024, 1025, 3072, 4096, 4097, 9000];
    for (start, &from) in lengths.iter().enumerate() {
        let mut db = made();
        let mut value = bytes(start, from);
        let key = b"v";
        let absent = from == 0;
        commit(&mut db, |db| {
            if !absent {
                db.put(b"t", key, &value).expect("a write is open");
            }
            db.put(b"t", b"beside", b"a row beside it").expect("a write is open");
        });
        for (n, &len) in more.iter().enumerate() {
            let each = bytes(100 + n, len);
            let in_one = n % 3 == 2;
            commit(&mut db, |db| {
                let there = append(db, key, &each[..len / 2]);
                assert_eq!(there, !(absent && n == 0), "from {from}, append {n}");
                if in_one {
                    // A read in the write has what was appended in it.
                    let mut so_far = value.clone();
                    so_far.extend_from_slice(&each[..len / 2]);
                    assert_eq!(db.get(At::Writing, b"t", key).expect("it is read"), Some(so_far));
                }
                assert!(append(db, key, &each[len / 2..]));
            });
            value.extend_from_slice(&each);
            assert_eq!(db.get(At::Newest, b"t", key).expect("it is read"), Some(value.clone()), "from {from}, {n}");
            assert_eq!(db.content_hash(At::Newest, b"t").expect("it is read"), sum(&mut db), "from {from}, {n}");
        }
        // Nothing appended is nothing changed.
        commit(&mut db, |db| assert!(append(db, key, b"")));
        assert_eq!(db.get(At::Newest, b"t", key).expect("it is read"), Some(value));
    }
}

/// A commit held reads the value as it was, while appends go on after it and write in what the commits between them
/// freed. What each page is, and when it is freed, the accounting checks hold (`account.rs`).
#[test]
fn a_held_commit_reads_the_value_as_it_was() {
    let mut db = made();
    let mut value = bytes(0, 5 * PAGE + 100);
    commit(&mut db, |db| assert!(!append(db, b"v", &value)));
    commit(&mut db, |db| assert!(append(db, b"v", b"one")));
    value.extend_from_slice(b"one");
    let held = db.hold();
    let then = value.clone();
    for n in 0..40 {
        let more = bytes(n, 700 + n * 300);
        commit(&mut db, |db| assert!(append(db, b"v", &more)));
        value.extend_from_slice(&more);
        assert_eq!(db.get(At::Held(held), b"t", b"v").expect("it is read"), Some(then.clone()), "append {n}");
        if n == 20 {
            db.let_go(held).expect("it is held");
            let again = db.hold();
            assert_eq!(db.get(At::Held(again), b"t", b"v").expect("it is read"), Some(value.clone()));
            db.let_go(again).expect("it is held");
            break;
        }
    }
    assert_eq!(db.get(At::Newest, b"t", b"v").expect("it is read"), Some(value));
}

/// Appends to one key many times in one write that spills what it has every few operations, gone back on to marks and
/// committed: the value is what was appended and not gone back on.
#[test]
fn appends_in_a_write_that_spills_and_goes_back_to_marks() {
    let mut db = made();
    db.set_bound(1);
    let mut value = Vec::new();
    for round in 0..6 {
        commit(&mut db, |db| {
            for n in 0..40 {
                let more = bytes(round * 100 + n, 300 + n * 97 % 3000);
                let mark = db.savepoint().expect("a write is open");
                append(db, b"v", &more);
                db.put(b"t", format!("beside/{round}/{n}").as_bytes(), &bytes(n, 900)).expect("a write is open");
                if n % 4 == 3 {
                    db.rollback(mark).expect("it is set");
                } else {
                    db.release(mark).expect("it is set");
                    value.extend_from_slice(&more);
                }
            }
        });
        assert_eq!(db.get(At::Newest, b"t", b"v").expect("it is read"), Some(value.clone()), "round {round}");
        assert_eq!(db.content_hash(At::Newest, b"t").expect("it is read"), sum(&mut db), "round {round}");
    }
    // A write given up leaves the value as it was.
    db.begin().expect("no write is open");
    append(&mut db, b"v", b"given up");
    db.abort().expect("a write is open");
    assert_eq!(db.get(At::Newest, b"t", b"v").expect("it is read"), Some(value));
}

/// A tree that sums a field has the field of a value appended to, and one too short for it is not appended to.
#[test]
fn a_value_appended_to_is_summed_and_one_too_short_for_the_field_is_refused() {
    use hardwood_format::catalog::{Field, Layout};
    let mut db = made();
    let layout = Layout { sum: Some(Field { at: 2, width: 2 }), least_and_greatest: None };
    commit(&mut db, |db| db.create_tree(b"t", layout).expect("it is made"));
    db.begin().expect("no write is open");
    assert_eq!(db.append(b"t", b"k", b"ab"), Err(Error::ValueLacksField));
    assert_eq!(db.append(b"t", b"k", b"ab\x01\x02"), Ok(false));
    assert_eq!(db.append(b"t", b"short", b"ab\x00\x03"), Ok(false));
    db.commit().expect("it is committed");
    assert_eq!(db.sum(At::Newest, b"t", &ALL), Ok(0x0105));
    assert_eq!(db.get(At::Newest, b"t", b"short"), Ok(Some(b"ab\x00\x03".to_vec())));
    db.begin().expect("no write is open");
    assert_eq!(db.append(b"t", b"k", &[0; 5000]), Ok(true));
    db.commit().expect("it is committed");
    assert_eq!(db.sum(At::Newest, b"t", &ALL), Ok(0x0105));
}

/// What an append reads of a value is held to its hash: a value whose last page or head is not what it was is not
/// appended to, and the write is as it was. A byte changed in its first run is not read by an append, and is found by the
/// next read of the value.
/// A short value appended to in pieces of many pages: from its first append its first run is within reach of a merge and
/// is never written again, and past several megabytes each append still resumes the value's hash from its head.
#[test]
fn a_value_appended_to_in_large_pieces_keeps_its_first_run_and_resumes_its_hash() {
    let mut db = made();
    let mut value = bytes(3, 2 * PAGE + 5);
    commit(&mut db, |db| db.put(b"t", b"v", &value).map(|_| ()).expect("a write is open"));
    let first = {
        let file = db.store().file().bytes();
        (1..file.len() / PAGE).find(|page| file[page * PAGE..].starts_with(&value[..PAGE])).expect("it lies somewhere")
    };
    for n in 1..=90 {
        let more = bytes(n + 10, 16 * PAGE + n * 13);
        commit(&mut db, |db| assert!(append(db, b"v", &more)));
        value.extend_from_slice(&more);
        let (_, runs) = head(&db, &value);
        assert_eq!((runs[0].page.get(), runs[0].pages), (first as u64, 2), "append {n}");
        if n % 15 == 0 {
            assert_eq!(db.get(At::Newest, b"t", b"v").expect("it is read"), Some(value.clone()), "append {n}");
        }
    }
    assert!(value.len() > 5 << 20, "{} bytes", value.len());
    assert_eq!(db.content_hash(At::Newest, b"t").expect("it is read"), sum(&mut db));
}

#[test]
fn a_value_that_is_not_what_its_hash_says_is_not_appended_to() {
    let damage = |db: &mut Db<Sim>, page: u64, at: usize| {
        let at = page * PAGE as u64 + at as u64;
        let mut was = [0];
        db.store().file().copy_out(at, &mut was).expect("it is read");
        db.store_mut().file_mut().write(at, &[was[0] ^ 1]).expect("it is written");
    };
    for (what, raw) in [
        ("its last page", true),
        ("its last page", false),
        ("its head's stack", false),
        ("its head's length", false),
        ("its head's hash", false),
        ("its first run", false),
    ] {
        let mut db = made();
        let mut value = bytes(1, 3 * PAGE + 10);
        commit(&mut db, |db| db.put(b"t", b"v", &value).map(|_| ()).expect("a write is open"));
        if !raw {
            commit(&mut db, |db| assert!(append(db, b"v", &bytes(2, 2 * PAGE))));
            value.extend_from_slice(&bytes(2, 2 * PAGE));
        }
        let (at, runs) = if raw {
            let file = db.store().file().bytes();
            let first =
                (1..file.len() / PAGE).find(|page| file[page * PAGE..].starts_with(&value[..PAGE])).expect("it lies");
            (0, vec![Run { page: hardwood_format::PageNumber::new(first as u64).expect("a page"), pages: 4 }])
        } else {
            head(&db, &value)
        };
        let last = runs.last().map(|run| run.page.get() + run.pages - 1).expect("it has a run");
        // A head's length is at 16 and its hash at 24: one more byte in the last page, and another hash.
        let in_the_head = match what {
            "its head's stack" => Some(40 + 12 * runs.len() + 3),
            "its head's length" => Some(16),
            "its head's hash" => Some(24),
            _ => None,
        };
        match what {
            "its last page" => damage(&mut db, last, 5),
            // Whole again, so that what is wrong is what it keeps.
            _ if in_the_head.is_some() => {
                damage(&mut db, at, in_the_head.expect("it is in the head"));
                let mut page = vec![0; PAGE];
                db.store().file().copy_out(at * PAGE as u64, &mut page).expect("it is read");
                page::seal(&mut page).expect("it is a page");
                db.store_mut().file_mut().write(at * PAGE as u64, &page).expect("it is written");
                assert!(Head::read(&page).is_ok());
            }
            _ => damage(&mut db, runs[0].page.get(), 7),
        }
        db.begin().expect("no write is open");
        let appended = db.append(b"t", b"v", b"more");
        if what == "its first run" {
            assert_eq!(appended, Ok(true), "{what}");
            assert!(matches!(db.get(At::Writing, b"t", b"v"), Err(Error::NotTheTree(_))), "{what}");
        } else {
            assert!(matches!(appended, Err(Error::NotTheTree(_))), "{what}, raw {raw}: {appended:?}");
            assert_eq!(db.done().map(<[_]>::len), Ok(0), "{what}");
        }
        db.abort().expect("a write is open");
    }
}

/// The bytes the file's log says were copied out of it since it was last forgotten, by the pages they were in.
fn read_pages(db: &Db<Sim>) -> BTreeSet<u64> {
    let mut pages = BTreeSet::new();
    for (asked, _) in db.store().file().log() {
        if let hardwood_sim::Asked::CopyOut { at, len } = asked
            && len > 0
        {
            pages.extend(at / PAGE as u64..=(at + len as u64 - 1) / PAGE as u64);
        }
    }
    pages
}

/// A value made too long for a cell by appends, from nothing or from a cell, is appended to again from its head: the next
/// append reads its head and its last page, and nothing else of it.
#[test]
fn a_value_an_append_made_long_is_appended_to_again_without_reading_it() {
    for was in [&b""[..], b"in a cell"] {
        let mut db = made();
        let mut value = was.to_vec();
        if !was.is_empty() {
            commit(&mut db, |db| db.put(b"t", b"v", was).map(|_| ()).expect("a write is open"));
        }
        let more = bytes(1, 64 * PAGE);
        commit(&mut db, |db| assert_eq!(append(db, b"v", &more), !was.is_empty()));
        value.extend_from_slice(&more);
        db.forget();
        db.store_mut().file_mut().forget_log();
        commit(&mut db, |db| assert!(append(db, b"v", b"more")));
        value.extend_from_slice(b"more");
        let read = read_pages(&db);
        assert!(read.len() <= 8, "{} pages read to append to a value of 64, from {was:?}", read.len());
        assert_eq!(db.get(At::Newest, b"t", b"v").expect("it is read"), Some(value), "from {was:?}");
    }
}

/// A row changed beside a value appended to, in its leaf, carries the value on as it lies: neither the write nor its
/// commit reads its head or any of its runs, and it reads as it did.
#[test]
fn a_value_appended_to_is_carried_beside_a_change_without_being_read() {
    let mut db = made();
    let mut value = bytes(1, 3 * PAGE + 10);
    commit(&mut db, |db| db.put(b"t", b"v", &value).map(|_| ()).expect("a write is open"));
    commit(&mut db, |db| assert!(append(db, b"v", &bytes(2, 2 * PAGE))));
    value.extend_from_slice(&bytes(2, 2 * PAGE));
    let (at, runs) = head(&db, &value);
    let mut lies = pages_of(&runs);
    lies.insert(at);
    db.forget();
    db.store_mut().file_mut().forget_log();
    commit(&mut db, |db| assert!(!db.put(b"t", b"w", b"beside").expect("a write is open")));
    let read = read_pages(&db);
    assert!(read.is_disjoint(&lies), "read {read:?} of the value's {lies:?}");
    assert_eq!(db.get(At::Newest, b"t", b"v").expect("it is read"), Some(value));
}

/// A head is believed no further than the file goes: one whole and of the value, but with a run that begins within the
/// file and ends past what is given out, is not appended to, though an append reads only the value's last run; and the
/// write is as it was.
#[test]
fn a_head_with_a_run_past_the_file_is_not_appended_to() {
    let mut db = made();
    let mut value = bytes(1, 3 * PAGE + 10);
    commit(&mut db, |db| db.put(b"t", b"v", &value).map(|_| ()).expect("a write is open"));
    commit(&mut db, |db| assert!(append(db, b"v", &bytes(2, 2 * PAGE))));
    value.extend_from_slice(&bytes(2, 2 * PAGE));
    let (at, mut runs) = head(&db, &value);
    assert!(runs.len() == 2 && runs[0].pages > 1, "{runs:?}");
    runs[0].page = hardwood_format::PageNumber::new(db.store().end() - 1).expect("a page");
    let mut page = vec![0; PAGE];
    db.store().file().copy_out(at * PAGE as u64, &mut page).expect("it is read");
    let (stamp, stack) = {
        let head = Head::read(&page).expect("it is a head");
        (head.header().stamp, head.stack().collect::<Vec<_>>())
    };
    hardwood_format::head::write(&mut page, stamp, value.len() as u64, Blake3::of(&value), &runs, &stack)
        .expect("it is a head");
    db.store_mut().file_mut().write(at * PAGE as u64, &page).expect("it is written");
    db.begin().expect("no write is open");
    let appended = db.append(b"t", b"v", b"more");
    assert!(matches!(appended, Err(Error::Store(hardwood_kernel::store::Error::NoSuchPage(_)))), "{appended:?}");
    assert_eq!(db.done().map(<[_]>::len), Ok(0));
    db.abort().expect("a write is open");
}

/// What a write appends counts toward its bound as what it puts does: a value appended to past the bound spills.
#[test]
fn what_is_appended_counts_toward_the_bound() {
    let mut db = made();
    db.set_bound(16);
    db.begin().expect("no write is open");
    let value = bytes(1, 32 * PAGE);
    assert!(!append(&mut db, b"v", &value));
    assert!(!db.spilled_pages().is_empty(), "{} pages appended and none spilled", 32);
    db.commit().expect("it is committed");
    assert_eq!(db.get(At::Newest, b"t", b"v").expect("it is read"), Some(value));
}

/// A few bytes appended to a value of many runs are what a write holds of it in memory, with where its runs lie: a page's
/// worth at most, however many pages the value is. Beside it the write holds its leaf: some bytes of a row where it
/// holds it as rows, and a page where it holds it as its page's bytes (W5).
#[test]
fn a_few_bytes_appended_to_a_value_of_many_runs_hold_little_in_memory() {
    #[cfg(debug_assertions)]
    {
        a_few_bytes_appended_hold_little(true, 1);
    }
    a_few_bytes_appended_hold_little(false, 2);
}

fn a_few_bytes_appended_hold_little(by_rows: bool, held: usize) {
    let mut db = made();
    #[cfg(debug_assertions)]
    db.write_by_rows(by_rows);
    let _ = by_rows;
    let mut value = bytes(0, 256 * PAGE);
    commit(&mut db, |db| db.put(b"t", b"v", &value).map(|_| ()).expect("a write is open"));
    // Each a whole number of pages and less than half the one before: none is merged, and the value ends a page.
    for (n, pages) in [64, 16, 4, 1].into_iter().enumerate() {
        let more = bytes(n + 1, pages * PAGE);
        commit(&mut db, |db| assert!(append(db, b"v", &more)));
        value.extend_from_slice(&more);
    }
    assert_eq!(head(&db, &value).1.len(), 5);
    db.begin().expect("no write is open");
    assert!(append(&mut db, b"v", b"x"));
    assert_eq!(db.held_pages(), held, "by rows {by_rows}");
    db.commit().expect("it is committed");
    value.push(b'x');
    assert_eq!(db.get(At::Newest, b"t", b"v").expect("it is read"), Some(value));
}
