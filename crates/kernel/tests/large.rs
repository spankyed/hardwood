//! A transaction larger than a record, over the simulated machine: it is a series of records, parts and then its
//! commit, each holding whole operations; it is committed exactly when its commit record is whole, by its writer, by
//! the next writer that finds it, or by recovery; and one operation no record holds is refused.

use hardwood_format::journal::{Kind, Record};
use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Error, Hold};
use hardwood_kernel::journal::{Journal, LEAST};
use hardwood_kernel::system::{File as _, System};
use hardwood_kernel::tree::At;
use hardwood_sim::machine::{Machine, Process};
use hardwood_sim::schedule::{self, Deaths, Ended, Part};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;
const ALL: (std::ops::Bound<Vec<u8>>, std::ops::Bound<Vec<u8>>) =
    (std::ops::Bound::Unbounded, std::ops::Bound::Unbounded);

type Rows = Vec<(Vec<u8>, Vec<u8>)>;

fn rows(hold: &mut Hold<Process>) -> Rows {
    match hold.tree().scan(At::Newest, b"t", &ALL, false, usize::MAX) {
        Err(hardwood_kernel::tree::Error::NoSuchTree) => Vec::new(),
        rows => rows.expect("it is read"),
    }
}

/// Every record's kind, read from the journal's files.
fn kinds(machine: &Machine) -> Vec<Kind> {
    let mut process = machine.process();
    let mut journal = Journal::open(&mut process, WHICH, LEAST).expect("it is there");
    let mut reading = journal.read();
    let mut all = Vec::new();
    while let Some((_, record)) = reading.next(&mut process).expect("the system answers") {
        all.push(record.kind);
    }
    all
}

/// A transaction of `values` puts of `len` bytes each, more than one record holds together.
fn large<S: System>(hold: &mut Hold<S>, values: u8, len: usize) -> Result<Seq, Error> {
    hold.transact(|db| {
        for n in 0..values {
            db.put(b"t", &[n], &vec![n; len])?;
        }
        Ok(())
    })
    .map(|(seq, ())| seq)
}

#[test]
fn a_transaction_larger_than_a_record_is_parts_and_then_its_commit() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    // Five values of 400 KiB: two records' worth and more.
    let seq = large(&mut hold, 5, 400 << 10).expect("it is committed");
    let written = rows(&mut hold);
    assert_eq!(written.len(), 5);
    // Seals between segments aside, the parts come right before their commit.
    let all: Vec<Kind> = kinds(&machine).into_iter().filter(|kind| !matches!(kind, Kind::Seal { .. })).collect();
    let parts = all.iter().filter(|kind| **kind == Kind::Part).count();
    assert!(parts >= 2, "{all:?}");
    let at = all.iter().position(|kind| matches!(kind, Kind::Commit { seq: said, .. } if *said == seq));
    let at = at.expect("its commit is there");
    assert!(all[at - parts..at].iter().all(|kind| *kind == Kind::Part), "{all:?}");
    // Another process follows it, and a recovery replays it from its records.
    let mut other = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    assert_eq!(other.catch_up(), Ok(seq));
    assert_eq!(rows(&mut other), written);
    hold.sync().expect("it syncs");
    drop((hold, other));
    machine.restart(0);
    let mut opened = Hold::open(machine.process(), WHICH, LEAST).expect("it is recovered");
    assert_eq!(opened.lock_file().committed(), seq);
    assert_eq!(rows(&mut opened), written);
}

/// An operation no record holds is refused, and nothing of it is journaled. A value no record holds is linked
/// (`Db::put`), so the operation is one whose key no record holds.
#[test]
fn an_operation_no_record_holds_is_refused_and_nothing_is_written() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let before = kinds(&machine);
    let refused = hold.transact(|db| db.put(b"t", &vec![1; Record::MOST], b"v"));
    assert_eq!(refused.map(|(seq, _)| seq), Err(Error::TooLarge));
    assert_eq!(kinds(&machine), before);
    assert!(!hold.lock_file().state().in_progress);
    // One that just fits is committed.
    assert!(large(&mut hold, 1, Record::MOST - 40 - 24 - 64).is_ok());
}

/// A process that is to commit a transaction of three records dies at its call numbered `call`; then the next
/// writer goes on. Say whether it died, and what the next writer finds.
fn dies_at(call: u64) -> (Ended, Seq, Rows) {
    let machine = Machine::new();
    let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    maker.transact(|db| db.put(b"t", b"before", b"it")).expect("it is committed");
    let part: Part = Box::new(|process: &mut Process| {
        let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
        let _ = large(&mut hold, 5, 400 << 10);
    });
    let outcome = schedule::run(&machine, 1, Deaths::At { nth: 0, call }, vec![part]);
    assert_eq!(outcome.finding, None);
    let ended = *outcome.ended.values().next().expect("it ran");
    for (lock, process) in machine.held_by_the_dead() {
        machine.let_go(lock, process);
    }
    let whole = kinds(&machine).iter().any(|kind| matches!(kind, Kind::Commit { seq, .. } if *seq == Seq::new(1, 3)));
    let mut next = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    let committed = next.catch_up().expect("the next writer goes on");
    assert_eq!(committed == Seq::new(1, 3), whole, "call {call}: committed exactly when its commit record is whole");
    let found = rows(&mut next);
    // The next writer's commit follows what it found, and recovery comes to the same.
    let (seq, ()) = next.transact(|db| db.put(b"t", b"after", b"too").map(|_| ())).expect("it is committed");
    assert_eq!(seq, committed.next().expect("there is room"), "call {call}");
    let after = rows(&mut next);
    next.sync().expect("it syncs");
    drop((maker, next));
    machine.restart(0);
    let mut opened = Hold::open(machine.process(), WHICH, LEAST).expect("it is recovered");
    assert_eq!(rows(&mut opened), after, "call {call}");
    (ended, committed, found)
}

#[test]
fn a_writer_that_dies_at_any_call_of_a_large_transaction_leaves_all_of_it_or_none() {
    let (mut none, mut all) = (0, 0);
    for call in 0.. {
        let (ended, committed, found) = dies_at(call);
        match found.len() {
            1 => {
                assert_eq!(committed, Seq::new(1, 2), "call {call}");
                none += 1;
            }
            6 => {
                assert_eq!(committed, Seq::new(1, 3), "call {call}");
                all += 1;
            }
            other => panic!("call {call}: {other} rows, part of a transaction"),
        }
        if ended == Ended::Finished {
            break;
        }
    }
    assert!(none > 0 && all > 0, "{none} left nothing, {all} left all of it");
}

/// A writer that dies with its parts written and its commit not, those parts made durable, and then a loss of
/// power: recovery finds the parts with nothing after them and begins an epoch after them, and the commit after
/// that, replayed by the next recovery, is its own operations and none of theirs.
#[test]
fn parts_a_dead_writer_left_are_not_replayed_with_the_commit_after_a_recovery() {
    let mut kept = 0;
    for call in 0.. {
        let machine = Machine::new();
        let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        maker.transact(|db| db.put(b"t", b"before", b"it")).expect("it is committed");
        maker.sync().expect("it syncs");
        let part: Part = Box::new(|process: &mut Process| {
            let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
            let _ = large(&mut hold, 5, 400 << 10);
        });
        let outcome = schedule::run(&machine, 1, Deaths::At { nth: 0, call }, vec![part]);
        // A writer that panicked did not die, and never finishes: the run would go on for ever.
        assert_eq!(outcome.finding, None, "call {call}");
        if *outcome.ended.values().next().expect("it ran") == Ended::Finished {
            break;
        }
        for (lock, process) in machine.held_by_the_dead() {
            machine.let_go(lock, process);
        }
        drop(maker);
        // What the dead writer appended is made durable, as a sync of the segment by anyone may.
        let mut process = machine.process();
        for number in process.segments().expect("they are listed") {
            let mut file = process.segment(number, false).expect("it opens").expect("it is there");
            file.sync().expect("it syncs");
        }
        process.sync_directory().expect("it syncs");
        drop(process);
        machine.restart(0);
        let whole =
            kinds(&machine).iter().any(|kind| matches!(kind, Kind::Commit { seq, .. } if *seq == Seq::new(1, 3)));
        kept += usize::from(!whole && kinds(&machine).contains(&Kind::Part));
        let mut opened = Hold::open(machine.process(), WHICH, LEAST).expect("it is recovered");
        opened.transact(|db| db.put(b"t", b"after", b"too").map(|_| ())).expect("it is committed");
        let after = rows(&mut opened);
        opened.sync().expect("it syncs");
        drop(opened);
        machine.restart(0);
        let reopened = Hold::open(machine.process(), WHICH, LEAST);
        let mut reopened = reopened.unwrap_or_else(|error| panic!("call {call}: {error:?}"));
        assert_eq!(rows(&mut reopened), after, "call {call}");
    }
    assert!(kept > 10, "only {kept} runs left parts with no commit for recovery to find");
}

/// A transaction of three records whose writer is refused at each of its calls to the journal's segments in turn,
/// those it makes as it goes among them: what is committed is all of it or none, by the writer's own word; the writer, recovered if it is poisoned,
/// commits after it; another process follows; and recovery after a loss of power comes to the same.
#[test]
fn a_large_transaction_refused_at_any_call_to_the_journal_is_all_or_none_and_the_writer_goes_on() {
    use hardwood_sim::machine::Name;

    let (mut none, mut all) = (0, 0);
    for after in 0.. {
        let machine = Machine::new();
        let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        hold.transact(|db| db.put(b"t", b"before", b"it")).expect("it is committed");
        machine.refuse_after(|name| matches!(name, Name::Segment(_)), Some(after));
        let said = large(&mut hold, 5, 400 << 10);
        // A transaction that made no more calls than this is not refused, and the run is the last.
        let last = machine.is_to_refuse();
        machine.refuse_after(|_| false, None);
        assert!(!last || said.is_ok(), "after {after}: {said:?}");
        let mut next = hold.transact(|db| db.put(b"t", b"after", b"too").map(|_| ()));
        if next == Err(Error::Poisoned) {
            hold.recover().unwrap_or_else(|error| panic!("after {after}: {error:?}"));
            next = hold.transact(|db| db.put(b"t", b"after", b"too").map(|_| ()));
        }
        let (seq, ()) = next.unwrap_or_else(|error| panic!("after {after}, {said:?}: {error:?}"));
        let rows_now = rows(&mut hold);
        match rows_now.len() {
            2 => {
                assert!(
                    matches!(said, Err(Error::System(_) | Error::Unknown | Error::Poisoned)),
                    "after {after}: {said:?}"
                );
                none += 1;
            }
            7 => {
                assert!(matches!(said, Ok(_) | Err(Error::Unknown | Error::Poisoned)), "after {after}: {said:?}");
                all += 1;
            }
            other => panic!("after {after}: {other} rows, part of a transaction"),
        }
        let mut other = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
        assert_eq!(other.catch_up(), Ok(seq), "after {after}");
        assert_eq!(rows(&mut other), rows_now, "after {after}");
        hold.sync().unwrap_or_else(|error| panic!("after {after}: {error:?}"));
        drop((hold, other));
        machine.restart(0);
        let mut opened = Hold::open(machine.process(), WHICH, LEAST).expect("it is recovered");
        assert_eq!(rows(&mut opened), rows_now, "after {after}");
        if last {
            break;
        }
    }
    assert!(none > 0 && all > 0, "{none} left none, {all} all");
}
