//! What a write asks of the data file's length as it opens (`cost.write-begins-without-a-measure`, W11): nothing,
//! where the count of takes of the writer lock is as this process's last take left it, since nobody has held the lock
//! since and the file is as long as this process knows; and once, measured, where another process has taken it, where
//! this process's last take unwound, and where a grow or cut of its was refused. A grow is handed the length it knows,
//! which the simulated machine holds to the file's at every grow.
//!
//! A build with checks asks the length at every take, to hold what the process knows to it, and at every grow, to
//! hold what the grow was handed to it; so there the figures are those asks, and the moved takes ask no more.

use crate::counted;

use std::panic::{AssertUnwindSafe, catch_unwind};

use hardwood_kernel::commit::Hold;
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::System;
use hardwood_sim::machine::Machine;

use counted::{Counted, Of};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;
const CHECKED: bool = cfg!(debug_assertions);

/// Commit `n`: a row put whose value takes pages of its own, so that commits grow the file now and then.
fn commit<S: System>(hold: &mut Hold<S>, n: u32) {
    hold.transact(|db| db.put(b"t", &n.to_be_bytes(), &vec![n as u8; 6_000]).map(|_| ())).expect("it is committed");
}

/// How many times the data file was asked its length, and grown, since the counts were last taken; the counts taken.
fn taken(of: &Of) -> (u64, u64) {
    let mut of = of.borrow_mut();
    let asked = (of.get("len data").copied().unwrap_or(0), of.get("grow data").copied().unwrap_or(0));
    of.clear();
    asked
}

/// What a commit asks of the data file's length, in each build: none in a release build, where nobody has taken the
/// lock since; with checks, one as it opens and one at each grow.
fn alone(grows: u64) -> u64 {
    if CHECKED { 1 + grows } else { 0 }
}

/// A writer alone asks nothing of the data file's length, a hundred commits that grow the file among them.
// holds: cost.write-begins-without-a-measure
#[test]
fn a_writer_alone_asks_nothing_of_the_data_files_length() {
    let machine = Machine::new();
    let (system, _, of) = Counted::by_file(machine.process());
    let mut writer = Hold::make(system, PAGE, WHICH, LEAST, 1).expect("it is made");
    commit(&mut writer, 0);
    taken(&of);
    let mut grown = 0;
    for n in 1..100 {
        commit(&mut writer, n);
        let asked = taken(&of);
        assert_eq!(asked.0, alone(asked.1), "commit {n}: {asked:?}");
        grown += asked.1;
    }
    assert!(grown > 0, "no commit grew the file");
}

/// Another process's commit between two of the writer's: the writer's next measures the file once, whatever the other
/// did to it, and the one after asks nothing again. The other's grows are handed the length too.
// holds: cost.write-begins-without-a-measure
#[test]
fn a_commit_after_another_processs_measures_once() {
    let machine = Machine::new();
    let (system, _, of) = Counted::by_file(machine.process());
    let mut writer = Hold::make(system, PAGE, WHICH, LEAST, 1).expect("it is made");
    let mut other = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
    commit(&mut writer, 0);
    for n in 1..30 {
        commit(&mut other, 1_000 + n);
        taken(&of);
        commit(&mut writer, n);
        let after = taken(&of);
        assert_eq!(after.0, if CHECKED { 1 + after.1 } else { 1 }, "the commit after another's, {n}: {after:?}");
        commit(&mut writer, 100 + n);
        let again = taken(&of);
        assert_eq!(again.0, alone(again.1), "the commit after that, {n}: {again:?}");
    }
}

/// A write that panics under the writer lock, its pages perhaps grown into the file first: what it did is not known,
/// and the next take measures once, though nobody else has taken the lock.
// holds: cost.write-begins-without-a-measure
#[test]
fn a_commit_after_a_write_that_panicked_measures_once() {
    let machine = Machine::new();
    let (system, _, of) = Counted::by_file(machine.process());
    let mut writer = Hold::make(system, PAGE, WHICH, LEAST, 1).expect("it is made");
    commit(&mut writer, 0);
    for n in 1..10u32 {
        let unwound = catch_unwind(AssertUnwindSafe(|| {
            let _ = writer.transact(|db| {
                db.put(b"t", &n.to_be_bytes(), &vec![9; 60_000])?;
                panic!("a write that panics");
                #[allow(unreachable_code, reason = "the closure answers as a write does")]
                Ok(())
            });
        }));
        assert!(unwound.is_err(), "it unwound");
        taken(&of);
        commit(&mut writer, n);
        let after = taken(&of);
        assert_eq!(after.0, if CHECKED { 1 + after.1 } else { 1 }, "the commit after the panic, {n}: {after:?}");
        commit(&mut writer, 100 + n);
        let again = taken(&of);
        assert_eq!(again.0, alone(again.1), "the commit after that, {n}: {again:?}");
    }
}

/// A write held open across calls and abandoned, as the door abandons one whose thread unwinds, its pages perhaps
/// grown into the file first: the next take measures once, though nobody else has taken the lock.
// holds: cost.write-begins-without-a-measure
#[test]
fn a_commit_after_a_write_abandoned_measures_once() {
    let machine = Machine::new();
    let (system, _, of) = Counted::by_file(machine.process());
    let mut writer = Hold::make(system, PAGE, WHICH, LEAST, 1).expect("it is made");
    commit(&mut writer, 0);
    for n in 1..10u32 {
        writer.begin().expect("it begins");
        writer.tree().put(b"t", &n.to_be_bytes(), &vec![9; 60_000]).expect("it is put");
        writer.abandon();
        taken(&of);
        commit(&mut writer, n);
        let after = taken(&of);
        assert_eq!(after.0, if CHECKED { 1 + after.1 } else { 1 }, "the commit after the abandoned, {n}: {after:?}");
        commit(&mut writer, 100 + n);
        let again = taken(&of);
        assert_eq!(again.0, alone(again.1), "the commit after that, {n}: {again:?}");
    }
}
