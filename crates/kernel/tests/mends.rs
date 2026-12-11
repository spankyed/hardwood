//! What a writer holds back while it makes more than one commit in one turn at the lock: a dead writer's, which it
//! mends, or its epoch's, and then its own. A reader that starts at any of its calls reads its snapshot whole, and the
//! checkpoints a recovery may start from are whole.

use crate::between;
use crate::chain;

use std::cell::RefCell;
use std::rc::Rc;

use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Hold, Reader};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::System;
use hardwood_kernel::tree::At;
use hardwood_sim::machine::{Machine, Name, Process};
use hardwood_sim::schedule::{self, Deaths, Part};

use crate::between::between;

/// A reader gone on: the commit it reads, whether it was given its number, and its tree.
type Goes = (Seq, bool, hardwood_kernel::tree::Db<<Process as System>::File>);

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;
const ROWS: u8 = 24;
const ALL: (std::ops::Bound<Vec<u8>>, std::ops::Bound<Vec<u8>>) =
    (std::ops::Bound::Unbounded, std::ops::Bound::Unbounded);

/// A commit that writes every row over.
fn over<S: System>(hold: &mut Hold<S>, with: u8) -> Seq {
    hold.transact(|db| (0..ROWS).try_for_each(|n| db.put(b"t", &[n], &[with; 300]).map(|_| ())))
        .expect("it is committed")
        .0
}

/// What a reader reads, every page read again and held to its parent: the one byte every row is of, and the commit.
fn whole(reader: &mut Reader<Process>, said: &str) -> (Seq, u8) {
    let rows = reader
        .read(|db| {
            db.forget();
            db.verify(Seq::NONE)?;
            db.scan(At::Newest, b"t", &ALL, false, usize::MAX)
        })
        .unwrap_or_else(|refused| panic!("{said}: {refused:?}"));
    assert_eq!(rows.len(), usize::from(ROWS), "{said}");
    let with = rows[0].1[0];
    assert!(rows.iter().all(|(_, value)| *value == vec![with; 300]), "{said}: rows of more than one commit");
    (reader.seq(), with)
}

/// The pages a commit is found by: its catalog's root, and the chain that says its space. The copy in use's.
fn found_by(machine: &Machine, hold: &Hold<Process>) -> Vec<u64> {
    let lock = hold.lock_file();
    let words = lock.words(lock.state().in_use);
    let file = machine.bytes(Name::Data).expect("it is there");
    let space = words.space.map(|space| chain::pages(&file, space, u64::from(PAGE)));
    let root = words.catalog.map(|(child, _)| child.page.get());
    space.into_iter().flatten().map(|(page, _)| page).chain(root).collect()
}

/// That no page of `pages` is free to a writer.
fn none_is_free<S: System>(hold: &mut Hold<S>, pages: &[u64], said: &str) {
    let free: Vec<(u64, u64)> = hold.tree().space().free().collect();
    let lost: Vec<u64> = pages
        .iter()
        .copied()
        .filter(|page| free.iter().any(|(first, len)| (*first..first + len).contains(page)))
        .collect();
    assert!(lost.is_empty(), "{said}: pages {lost:?} of a snapshot being read are free: {free:?}");
}

/// A writer that dies at `call` of a commit that writes every row over with `with`, its locks let go.
fn dies(machine: &Machine, call: u64, with: u8) -> bool {
    let part: Part = Box::new(move |process: &mut Process| {
        let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
        // The schedule moves the clock: no reader's lease ends by it.
        hold.set_lease(u64::MAX / 2);
        over(&mut hold, with);
    });
    let outcome = schedule::run(machine, 1, Deaths::At { nth: 0, call }, vec![part]);
    for (lock, process) in machine.held_by_the_dead() {
        machine.let_go(lock, process);
    }
    let died = matches!(outcome.ended.values().next(), Some(schedule::Ended::Died(_)));
    died
}

/// Databases of a few commits, with no checkpoint taken of them, one, or two.
fn made(checkpoints: u8) -> (Machine, Hold<Process>) {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    for n in 0..6 {
        over(&mut hold, n);
        if n % 3 == 1 && n / 3 < checkpoints {
            hold.checkpoint().expect("it is taken");
        }
    }
    (machine, hold)
}

/// A reader started by another process at each call of a writer whose first act is to mend what a dead one left, and
/// which then commits, with nothing else holding anything: it reads whole what it reads.
#[test]
fn readers_read_whole_what_they_read_while_a_dead_writer_s_commit_is_mended() {
    let (mut runs, mut mended) = (0, 0);
    for checkpoints in [0, 2] {
        // The deaths that leave the in-progress word set, by what the mend comes to: the first and the last of each.
        let mut deaths: Vec<(u64, Option<u8>)> = Vec::new();
        for call in 0.. {
            let (machine, hold) = made(checkpoints);
            if !dies(&machine, call, 100) {
                break;
            }
            if hold.lock_file().state().in_progress {
                let published = hold.lock_file().words(hold.lock_file().state().in_use).committed;
                let before = hold.lock_file().committed();
                let mut mends = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
                mends.catch_up().expect("it mends");
                let row = mends.tree().get(At::Newest, b"t", &[0]).expect("read").map(|value| value[0]);
                // One that died switched is another kind: its root or its number is yet to be stored.
                deaths.push((call, row.filter(|_| published == before)));
            }
        }
        let mut calls = Vec::new();
        for kind in [Some(5), Some(100), None] {
            let of: Vec<u64> = deaths.iter().filter(|(_, of)| *of == kind).map(|(call, _)| *call).collect();
            calls.extend(of.first().into_iter().chain(of.last()).copied());
        }
        assert!(calls.len() == 6, "{deaths:?}");
        for call in calls {
            for at in 0.. {
                let (machine, _) = made(checkpoints);
                dies(&machine, call, 100);
                let said = format!("{checkpoints} checkpoints, died at {call}, a reader at {at}");
                let started: Rc<RefCell<Option<Reader<Process>>>> = Rc::default();
                let mut other = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
                let into = Rc::clone(&started);
                let read_by: Rc<RefCell<Vec<u64>>> = Rc::default();
                let noted = Rc::clone(&read_by);
                let process = between::process(&machine);
                let me = process.me();
                let mut mends = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
                let seen = machine.clone();
                let more = between(
                    me,
                    at,
                    move || {
                        let found = found_by(&seen, &other);
                        let reader = other.read().expect("it reads");
                        // Of the commit the copy in use is of, unless it was published as it started.
                        let lock = other.lock_file();
                        if lock.words(lock.state().in_use).committed == reader.held() {
                            *noted.borrow_mut() = found;
                        }
                        *into.borrow_mut() = Some(reader);
                    },
                    || {
                        over(&mut mends, 101);
                    },
                );
                none_is_free(&mut mends, &read_by.borrow(), &said);
                // And more commits, by the same and by another, that would take what is free.
                for n in 102..105 {
                    over(&mut mends, n);
                }
                if let Some(mut reader) = started.borrow_mut().take() {
                    let (_, with) = whole(&mut reader, &said);
                    assert!([5, 100, 101].contains(&with), "{said}: {with}");
                    mended += usize::from(with == 100);
                }
                runs += 1;
                if !more {
                    break;
                }
            }
        }
    }
    eprintln!("mends: {runs} runs, {mended} read the mended commit");
    assert!(runs > 100 && mended > 0);
}

/// A reader of an older commit, reading since before the death, reads it whole after a writer's first act was to mend:
/// the mended commit takes no page of it.
#[test]
fn a_mend_takes_no_page_of_what_is_being_read() {
    let mut mended = 0;
    for checkpoints in 0..3 {
        for call in 0.. {
            // A reader from before the last commits, its lease long.
            let (machine, mut again) = made(checkpoints);
            again.set_lease(u64::MAX / 2);
            let mut reader = again.read().expect("it reads");
            let said = format!("{checkpoints} checkpoints, died at {call}");
            let was = whole(&mut reader, &said);
            for n in 10..14 {
                over(&mut again, n);
            }
            if !dies(&machine, call, 100) {
                break;
            }
            if !again.lock_file().state().in_progress {
                continue;
            }
            let mut mends = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
            mends.set_lease(u64::MAX / 2);
            mends.catch_up().expect("it mends");
            mended += usize::from(mends.tree().get(At::Newest, b"t", &[0]) == Ok(Some(vec![100; 300])));
            for n in 101..105 {
                over(&mut mends, n);
            }
            assert_eq!(whole(&mut reader, &said), was, "{said}");
        }
    }
    assert!(mended > 0);
}

/// The same of a session's first write, which begins its epoch: the epoch's commit and then its own.
#[test]
fn readers_read_whole_what_they_read_while_an_epoch_is_begun() {
    for checkpoints in 0..3 {
        for at in 0.. {
            let (machine, mut hold) = made(checkpoints);
            hold.sync().expect("it syncs");
            drop(hold);
            machine.restart(0);
            let said = format!("{checkpoints} checkpoints, a reader at {at}");
            let process = between::process(&machine);
            let me = process.me();
            let mut first = Hold::open(process, WHICH, LEAST).expect("it recovers");
            let started: Rc<RefCell<Option<Reader<Process>>>> = Rc::default();
            let into = Rc::clone(&started);
            let read_by: Rc<RefCell<Vec<u64>>> = Rc::default();
            let noted = Rc::clone(&read_by);
            let mut reads = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
            let seen = machine.clone();
            let more = between(
                me,
                at,
                move || {
                    let found = found_by(&seen, &reads);
                    let reader = reads.read().expect("it reads");
                    let lock = reads.lock_file();
                    if lock.words(lock.state().in_use).committed == reader.held() {
                        *noted.borrow_mut() = found;
                    }
                    *into.borrow_mut() = Some(reader);
                },
                || {
                    over(&mut first, 101);
                },
            );
            none_is_free(&mut first, &read_by.borrow(), &said);
            for n in 102..105 {
                over(&mut first, n);
            }
            if let Some(mut reader) = started.borrow_mut().take() {
                let (_, with) = whole(&mut reader, &said);
                assert!([5, 101].contains(&with), "{said}: {with}");
            }
            if !more {
                break;
            }
        }
    }
}

/// The checkpoints are whole after a mend, whichever call the dead writer died at: after a loss of power, what the
/// process that mended made durable is what is recovered.
#[test]
fn a_mend_takes_no_page_of_the_checkpoints() {
    let mut mended = 0;
    for checkpoints in 1..3 {
        for call in 0.. {
            let (machine, hold) = made(checkpoints);
            if !dies(&machine, call, 100) {
                break;
            }
            if !hold.lock_file().state().in_progress {
                continue;
            }
            drop(hold);
            let mut mends = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
            mends.catch_up().expect("it mends");
            mended += usize::from(mends.tree().get(At::Newest, b"t", &[0]) == Ok(Some(vec![100; 300])));
            // Commits that take what is free.
            for n in 101..105 {
                over(&mut mends, n);
            }
            let last = mends.sync().expect("it syncs");
            let rows = mends.tree().scan(At::Newest, b"t", &ALL, false, usize::MAX);
            drop(mends);
            machine.restart(call);
            let mut opened = Hold::open(machine.process(), WHICH, LEAST)
                .unwrap_or_else(|refused| panic!("{checkpoints} checkpoints, died at {call}: {refused:?}"));
            assert_eq!(opened.lock_file().committed(), last, "died at {call}");
            assert_eq!(opened.tree().scan(At::Newest, b"t", &ALL, false, usize::MAX), rows, "died at {call}");
        }
    }
    assert!(mended > 0);
}

/// A reader that had marked its slot before the mend, and goes on at each of the mending writer's calls: what it was
/// given, or loads, is no newer than the root it then loads, so what it reads is held for it.
#[test]
fn a_reader_pending_as_a_writer_mends_is_given_nothing_newer_than_the_root_it_loads() {
    use hardwood_kernel::readers::{Slot, WORDS};
    use hardwood_kernel::system::Shared;
    use hardwood_kernel::tree::Db;
    let mut given = 0;
    for call in 0.. {
        // A writer that died switched: its commit published, and its root or its number yet to be stored.
        let (machine, hold) = made(0);
        if !dies(&machine, call, 100) {
            break;
        }
        let lock = hold.lock_file();
        let switched = lock.state().in_progress && lock.words(lock.state().in_use).committed != lock.committed();
        if !switched {
            continue;
        }
        drop(hold);
        for at in 0.. {
            let (machine, _) = made(0);
            dies(&machine, call, 100);
            let said = format!("died at {call}, the reader goes on at {at}");
            // Its slot marked pending, as a reader's first step does.
            let mut reads = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
            let me = reads.system().me();
            let slots = reads.system().slots(me, 0, WORDS).expect("asked").expect("made");
            // Its block made and added for, before a slot in it is marked, as every process's reader does.
            reads.lock_file().join_members();
            slots.store(1, reads.system().now());
            slots.store(0, Slot::Pending.word());
            let process = between::process(&machine);
            let writer = process.me();
            let mut mends = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
            let read: Rc<RefCell<Option<Goes>>> = Rc::default();
            let into = Rc::clone(&read);
            let more = between(
                writer,
                at,
                move || {
                    let committed = reads.lock_file().committed();
                    let word = slots.load(0);
                    let (held, was_given) = match Slot::read(word, committed) {
                        Slot::Given(seq) => (seq, true),
                        Slot::Pending => (committed, false),
                        other => panic!("{other:?}"),
                    };
                    slots.swap(0, word, Slot::Holding(held).word()).expect("nothing else runs");
                    let mut db = Db::open(reads.system().data().expect("there")).expect("it opens");
                    let root = reads.lock_file().root();
                    let seq = db.follow_root(held, root).expect("the root is there");
                    assert!(seq >= held, "holds {held:?} and reads {seq:?}, which is older");
                    *into.borrow_mut() = Some((seq, was_given, db));
                },
                || {
                    over(&mut mends, 101);
                },
            );
            for n in 102..106 {
                over(&mut mends, n);
            }
            if let Some((_, was_given, mut db)) = read.borrow_mut().take() {
                db.forget();
                assert_eq!(db.verify(Seq::NONE), Ok(()), "{said}");
                given += usize::from(was_given);
            }
            if !more {
                break;
            }
        }
    }
    assert!(given > 0);
}
