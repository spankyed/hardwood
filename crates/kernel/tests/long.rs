//! Values longer than a journal record holds, put inside a write (`docs/plan.md`, Long values inside a write): written
//! into pages of the write's own, synced, read back and linked, leasing nothing, so that the commit's record names
//! where the value lies; what the write took and links nothing to free once it ends; a failed sync, its own or
//! another's while it held its turn, ending the session before its record; a dead writer's link mended with what it
//! names held out; and bytes appended a record's worth at a time.

use crate::chain;

use std::ops::Bound;

use hardwood_format::PageNumber;
use hardwood_format::hash::Blake3;
use hardwood_format::journal::{Kind, Op, Record};
use hardwood_format::leaf::{Limits, Spill};
use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Error, Hold};
use hardwood_kernel::journal::{Journal, LEAST};
use hardwood_kernel::system::System as _;
use hardwood_kernel::tree::{self, At};
use hardwood_sim::machine::{Machine, Name, Process};
use hardwood_sim::schedule::{self, Deaths, Ended, Part};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;
/// Three times what a record holds.
const LONG: usize = 3 << 20;
const _: () = assert!(LONG > 2 * Record::OPS);

fn made(machine: &Machine) -> Hold<Process> {
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    hold.transact(|db| db.put(b"other", b"k", b"v").map(|_| ())).expect("it is committed");
    hold
}

/// `len` bytes that differ from `seed` to `seed`.
fn bytes(seed: u64, len: usize) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x.to_le_bytes()[3]
        })
        .collect()
}

fn get<S: hardwood_kernel::system::System>(hold: &mut Hold<S>, tree: &[u8], key: &[u8]) -> Option<Vec<u8>> {
    hold.catch_up().expect("it follows");
    match hold.tree().get(At::Newest, tree, key) {
        Err(tree::Error::NoSuchTree) => None,
        got => got.expect("it is read"),
    }
}

/// Every process gone, and the locks they held let go.
fn all_die(machine: &Machine) {
    for number in machine.process().others().expect("they are listed") {
        machine.kill(number);
    }
    for (lock, of) in machine.held_by_the_dead() {
        machine.let_go(lock, of);
    }
}

/// A value three times what a record holds, put beside short ones, is committed with no lease; read by another
/// process and once the journal is replayed; and its commit's record names where it lies and holds none of it.
#[test]
fn a_put_no_record_holds_is_linked_from_pages_of_the_write_s_own() {
    let machine = Machine::new();
    let mut one = made(&machine);
    let mut two = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
    let value = bytes(1, LONG);
    let (seq, ()) = one
        .transact(|db| {
            db.put(b"t", b"a", b"short")?;
            db.put(b"t", b"long", &value)?;
            db.put(b"t", b"z", b"short").map(|_| ())
        })
        .expect("it is committed");
    assert_eq!(one.lock_file().leases().count(), 0);
    assert!(get(&mut two, b"t", b"long") == Some(value.clone()), "read by another");
    two.tree().verify(Seq::NONE).expect("it is what it says");
    let mut process = machine.process();
    let mut journal = Journal::open(&mut process, WHICH, LEAST).expect("it is found");
    let mut reading = journal.read();
    let mut linked = false;
    while let Some((_, record)) = reading.next(&mut process).expect("it is read") {
        if matches!(record.kind, Kind::Commit { seq: at, .. } if at == seq) {
            linked = record.ops().any(|op| matches!(op, Op::Link { key: b"long", .. }));
            assert!(record.bytes() < 1000, "{} bytes", record.bytes());
        }
    }
    assert!(linked, "its record links it");
    drop((one, two));
    all_die(&machine);
    let mut again = Hold::open(machine.process(), WHICH, LEAST).expect("it is replayed");
    assert!(get(&mut again, b"t", b"long") == Some(value), "replayed");
}

/// How the journal holds what was put under `key` in `tree`: `Some(true)` linked, `Some(false)` put whole in a record.
fn held_as(machine: &Machine, tree: &[u8], key: &[u8]) -> Option<bool> {
    let mut process = machine.process();
    let mut journal = Journal::open(&mut process, WHICH, LEAST).expect("it is found");
    let mut reading = journal.read();
    let mut held = None;
    while let Some((_, record)) = reading.next(&mut process).expect("it is read") {
        for op in record.ops() {
            match op {
                Op::Link { tree: t, key: k, .. } if t == tree && k == key => held = Some(true),
                Op::Put { tree: t, key: k, .. } if t == tree && k == key => held = Some(false),
                _ => {}
            }
        }
    }
    held
}

/// A put whose op is as long as a record holds is put whole in a record, and one a byte longer is linked: each read
/// as it was put.
#[test]
fn a_put_is_linked_exactly_when_no_record_holds_it() {
    for more in [0, 1] {
        let machine = Machine::new();
        let mut one = made(&machine);
        let len = Record::OPS - Op::Put { tree: b"t", key: b"k", value: &[] }.bytes() + more;
        let value = bytes(11, len);
        assert_eq!(Op::Put { tree: b"t", key: b"k", value: &value }.bytes(), Record::OPS + more);
        one.transact(|db| db.put(b"t", b"k", &value).map(|_| ())).expect("it is committed");
        assert_eq!(held_as(&machine, b"t", b"k"), Some(more == 1), "{more} more");
        assert!(get(&mut one, b"t", b"k") == Some(value), "{more} more");
    }
}

/// What a write took for a long value is free once it ends, if nothing it commits links it: put and then taken away,
/// put over, rolled back past, or given up with the write. The commit's pages of the chain the space is said in may
/// lie in it; and what is given back of a link the commit takes away is free to the commit's own pages, the catalog's
/// and, put over, a leaf.
#[test]
fn what_a_write_took_for_a_long_value_it_does_not_link_is_free_once_it_ends() {
    for how in 0..4 {
        let machine = Machine::new();
        let mut one = made(&machine);
        let mut taken = Vec::new();
        let ended = one.transact(|db| {
            let mark = db.savepoint()?;
            db.put(b"t", b"long", &bytes(2, LONG))?;
            taken = db.taken().to_vec();
            match how {
                0 => drop(db.delete(b"t", b"long")?),
                1 => drop(db.put(b"t", b"long", b"short")?),
                2 => db.rollback(mark)?,
                _ => return Err(tree::Error::NoWrite),
            }
            Ok(())
        });
        assert_eq!(ended.is_ok(), how != 3, "{how}");
        one.catch_up().expect("it follows");
        let free = one.tree().space().free_and_out();
        let space = one.tree().space_of(At::Newest).expect("it is there").expect("it has one");
        let file = machine.bytes(Name::Data).expect("it is there");
        let its: Vec<u64> = chain::pages(&file, space, u64::from(PAGE)).into_iter().map(|(page, _)| page).collect();
        let pages = taken.iter().flat_map(|&(first, pages)| first..first + pages);
        let held: Vec<u64> = pages
            .filter(|page| !its.contains(page))
            .filter(|page| !free.iter().any(|(at, n)| (*at..at + n).contains(page)))
            .collect();
        // What the commit wrote of its own takes the first free pages: the catalog's, when the value was taken away,
        // and a leaf's with it, when it was put over.
        let its_own = [1, 2, 0, 0][how];
        assert!(held.len() <= its_own && taken.len() == 1, "{how}: {held:?} of {taken:?} not free");
        assert_eq!(get(&mut one, b"t", b"long"), (how == 1).then(|| b"short".to_vec()), "{how}");
    }
}

/// A sync of a long value that fails ends the session: the write is refused as poisoned, whatever it answers.
#[test]
fn a_sync_that_fails_under_a_long_value_poisons_the_session() {
    for answered in [false, true] {
        let machine = Machine::new();
        let mut one = made(&machine);
        machine.refuse_next_sync(Name::Data);
        let said = one.transact(|db| {
            let put = db.put(b"t", b"long", &bytes(3, LONG));
            assert!(matches!(put, Err(tree::Error::Store(_))), "{put:?}");
            if answered { Ok(()) } else { put.map(|_| ()) }
        });
        assert_eq!(said, Err(Error::Poisoned), "answered {answered}");
        assert!(one.lock_file().generation().poisoned, "answered {answered}");
    }
}

/// Another process's sync that failed while a write held its turn, after the write's long value was synced and read
/// back: the write looks at the flag again before its first record, and is refused with nothing appended.
#[test]
fn a_write_that_put_a_long_value_looks_at_the_flag_again_before_its_first_record() {
    let machine = Machine::new();
    let mut one = made(&machine);
    let two = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
    let (committed, tail) = (one.lock_file().committed(), one.journal().tail());
    let said = one.transact(|db| {
        db.put(b"t", b"long", &bytes(4, LONG))?;
        two.lock_file().poison();
        Ok(())
    });
    assert_eq!(said, Err(Error::Poisoned));
    assert_eq!((one.lock_file().committed(), one.journal().tail()), (committed, tail));
}

/// A write that puts a long value past the end of the file and short ones beside it, and dies at each of its calls in
/// turn. Where its commit record is whole, the next writer mends it, holding out what its link names, which no lease
/// spares: the value is read as it was put, and every page is what its parent says.
#[test]
fn a_mend_holds_out_what_a_dead_writer_s_link_names() {
    let value = bytes(5, 2 << 20);
    let mut mended = 0;
    for call in 0.. {
        let machine = Machine::new();
        let mut one = made(&machine);
        let given = value.clone();
        let part: Part = Box::new(move |process: &mut Process| {
            let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
            hold.transact(|db| {
                db.put(b"t", b"long", &given)?;
                (0..400_u32).try_for_each(|n| db.put(b"beside", &n.to_be_bytes(), &[3; 200]).map(|_| ()))
            })
            .expect("it is committed");
        });
        let outcome = schedule::run(&machine, 1, Deaths::At { nth: 0, call }, vec![part]);
        if !matches!(outcome.ended.values().next(), Some(Ended::Died(_))) {
            break;
        }
        let before = one.lock_file().committed();
        for (held, of) in machine.held_by_the_dead() {
            machine.let_go(held, of);
        }
        one.catch_up().expect("it mends");
        if one.lock_file().committed() == before {
            continue;
        }
        assert!(get(&mut one, b"t", b"long") == Some(value.clone()), "dying at call {call}");
        one.tree().verify(Seq::NONE).expect("it is what it says");
        mended += 1;
    }
    assert!(mended > 10, "{mended}");
}

/// Bytes three times what a record holds, appended to a value and to a key with none, are added a record's worth at a
/// time in the one commit: read as they were added, and once the journal is replayed.
#[test]
fn bytes_no_record_holds_are_appended_a_record_s_worth_at_a_time() {
    let machine = Machine::new();
    let mut one = made(&machine);
    let (head, more) = (bytes(6, 5000), bytes(7, LONG));
    one.transact(|db| db.put(b"t", b"grown", &head).map(|_| ())).expect("it is committed");
    let said = one.transact(|db| Ok((db.append(b"t", b"grown", &more)?, db.append(b"t", b"new", &more)?)));
    assert_eq!(said.map(|(_, was)| was), Ok((true, false)));
    let whole = [head, more.clone()].concat();
    assert!(get(&mut one, b"t", b"grown") == Some(whole.clone()) && get(&mut one, b"t", b"new") == Some(more.clone()));
    drop(one);
    all_die(&machine);
    let mut again = Hold::open(machine.process(), WHICH, LEAST).expect("it is replayed");
    assert!(get(&mut again, b"t", b"grown") == Some(whole), "replayed");
    assert!(get(&mut again, b"t", b"new") == Some(more), "replayed");
    let all = (Bound::Unbounded, Bound::Unbounded);
    assert_eq!(again.tree().count(At::Newest, b"t", &all), Ok(2));
}

/// Bytes three times what a record holds, appended to a value by a write that spills what it has in memory as it goes,
/// its calls to the file refused at each in turn: where the append is refused, nothing of it is added, and the write
/// goes on to commit the value as it was. A spill that is refused is tried again, and the append goes on.
#[test]
fn bytes_no_record_holds_whose_append_is_refused_add_nothing() {
    let (head, more) = (bytes(8, 5000), bytes(9, LONG));
    let mut refused = 0;
    for after in 0.. {
        let machine = Machine::new();
        let mut one = made(&machine);
        one.transact(|db| db.put(b"t", b"grown", &head).map(|_| ())).expect("it is committed");
        let (mut appended, mut reached) = (Ok(true), true);
        one.transact(|db| {
            db.set_bound(0);
            machine.refuse_after(|name| name == Name::Data, Some(after));
            appended = db.append(b"t", b"grown", &more);
            reached = !machine.is_to_refuse();
            machine.refuse_after(|_| false, None);
            Ok(())
        })
        .expect("it is committed");
        if !reached {
            break;
        }
        let whole = [head.clone(), more.clone()].concat();
        let expected = if appended.is_ok() { whole } else { head.clone() };
        assert!(get(&mut one, b"t", b"grown") == Some(expected), "refused after {after}: {appended:?}");
        refused += usize::from(appended.is_err());
    }
    assert!(refused > 3, "{refused}");
}

/// A link inside a write of pages it took for a long value and then rolled back past is committed if it names those
/// pages, and refused if it runs a page past them or starts a page before them, a page no write took or leased.
#[test]
fn a_link_inside_a_write_names_no_page_but_what_it_took() {
    let value = bytes(10, LONG);
    for (before, past) in [(0, 0), (0, 1), (1, 0)] {
        let machine = Machine::new();
        let mut one = made(&machine);
        let said = one.transact(|db| {
            let mark = db.savepoint()?;
            db.put(b"t", b"long", &value)?;
            db.rollback(mark)?;
            let (first, pages) = db.taken()[0];
            let page = PageNumber::new(first - before).expect("past the header");
            let (len, hash) = match before + past {
                0 => (LONG as u64, Blake3::of(&value)),
                _ => ((before + pages + past) * u64::from(PAGE), [0; 16]),
            };
            db.link(b"t", b"linked", Spill { len, page, hash, head: false }).map(|_| ())
        });
        if before + past == 0 {
            said.expect("it is committed");
            assert!(get(&mut one, b"t", b"linked") == Some(value.clone()));
        } else {
            assert_eq!(said, Err(Error::NotLeased));
            assert_eq!(get(&mut one, b"t", b"linked"), None);
        }
    }
}

/// A long value put inside a write is on the medium before its commit's record: committed and made durable, then the
/// power cut, leaving of each file any of what a crash may, the value is read back whole once the database is opened.
#[test]
fn a_long_value_put_inside_a_write_is_on_the_medium_before_its_record() {
    let value = bytes(12, LONG);
    for seed in 0..8 {
        let machine = Machine::new();
        let mut one = made(&machine);
        one.transact(|db| db.put(b"t", b"long", &value).map(|_| ())).expect("it is committed");
        one.sync().expect("it is durable");
        drop(one);
        machine.restart(seed);
        let mut opened = Hold::open(machine.process(), WHICH, LEAST).expect("it is recovered");
        assert!(get(&mut opened, b"t", b"long") == Some(value.clone()), "seed {seed}");
    }
}

/// A put of a key so long that no record holds the put, beside a value short enough for a cell. A value is linked only
/// where it is longer than a cell holds, as a cell may name pages only for such a value (`format::leaf`), so the put
/// is not linked and is what the commit's record cannot hold: refused as too large, as any operation no record holds
/// is, with nothing committed and the next write committed as ever. Before, the value was linked though a link of it
/// fits a record, and the commit was refused by the leaf's writer as a tree no page may hold
/// (`NotTheTree(OverLimit)`). Each side of where a cell ends, in pages of 4,096 bytes and of 8,192, where a cell holds
/// more than [`tree::LIFTED`]: 100 bytes and all a cell holds are refused, and a byte more is linked and committed, its
/// link in the record.
#[test]
fn a_short_value_beside_a_key_no_record_holds_is_refused_as_too_large() {
    for (page, len) in
        [(PAGE, 100), (PAGE, 1_024), (PAGE, 1_025), (2 * PAGE, 1_500), (2 * PAGE, 2_048), (2 * PAGE, 2_049)]
    {
        let machine = Machine::new();
        let mut one = Hold::make(machine.process(), page, WHICH, LEAST, 1).expect("it is made");
        let value = bytes(21, len);
        let key = bytes(22, Record::OPS - Op::Put { tree: b"t", key: &[], value: &value }.bytes() + 1);
        let spill = Spill {
            len: len as u64,
            page: PageNumber::new(1).expect("not page 0"),
            hash: Blake3::of(&value),
            head: false,
        };
        assert!(Op::Link { tree: b"t", key: &key, value: spill }.bytes() <= Record::OPS, "a record would hold a link");
        let done = one.transact(|db| db.put(b"t", &key, &value).map(|_| ()));
        if len > Limits::of(page as usize).value {
            assert!(done.is_ok(), "{page}, {len}: {done:?}");
            assert_eq!(held_as(&machine, b"t", &key), Some(true), "{page}, {len}");
            assert!(get(&mut one, b"t", &key) == Some(value.clone()), "{page}, {len}");
        } else {
            assert!(matches!(done, Err(Error::TooLarge)), "{page}, {len}: {done:?}");
            assert_eq!(get(&mut one, b"t", &key), None, "{page}, {len}");
        }
        one.transact(|db| db.put(b"t", b"k", &value).map(|_| ())).expect("it is committed");
        assert!(get(&mut one, b"t", b"k") == Some(value), "{page}, {len}");
        one.tree().verify(Seq::NONE).expect("it is what it says");
    }
}
