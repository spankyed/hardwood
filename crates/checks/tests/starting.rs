//! Processes that start together: a process's own file, which is how every other knows it is there, is never there
//! unlocked for one that has not yet taken its lock. An opener that finds an own file it can lock takes it for a
//! process gone and forgets it, so a file made before its lock would have a process that joins in that moment be
//! one no other knows: its reader slots unread by every writer, and its own reads refused.

use hardwood_kernel::commit::Hold;
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::System;
use hardwood_sim::machine::{Machine, Process};
use hardwood_sim::schedule::{self, Deaths, Part};

const WHICH: [u8; 16] = *b"processes at one";

/// A process started and not yet joined, and another that opens in that moment: the first, once joined, is one
/// the second sees, and reads.
#[test]
fn a_process_that_started_before_another_opened_is_seen_once_it_joins() {
    let machine = Machine::new();
    drop(Hold::make(machine.process(), 4096, WHICH, LEAST, 1).expect("it is made"));
    let starting = machine.process();
    let number = starting.me();
    let mut opener = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
    let mut joined = Hold::join(starting, WHICH, LEAST, 1).expect("it joins");
    let others = opener.system().others().expect("they are listed");
    assert!(others.contains(&number), "process {number} joined, and the opener sees only {others:?}");
    // And it reads what the opener committed, by a slot the opener's writer can see.
    opener.transact(|db| db.put(b"t", b"k", b"v")).expect("it is committed");
    let read = joined.read().expect("it reads").read(|db| db.get(hardwood_kernel::tree::At::Newest, b"t", b"k"));
    assert_eq!(read, Ok(Some(b"v".to_vec())));
}

/// One process joins and reads while another opens and commits, in every order a seed draws: neither is refused,
/// and nothing a process does panics.
#[test]
fn a_process_that_joins_while_another_opens_reads_and_is_read_for() {
    for seed in 1..=300 {
        let machine = Machine::new();
        drop(Hold::make(machine.process(), 4096, WHICH, LEAST, 1).expect("it is made"));
        let joins: Part = Box::new(|process: &mut Process| {
            let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it joins");
            let reader = hold.read().expect("it reads");
            drop(reader);
        });
        let opens: Part = Box::new(|process: &mut Process| {
            let mut hold = Hold::open(process, WHICH, LEAST).expect("it opens");
            hold.transact(|db| db.put(b"t", b"k", b"v")).expect("it is committed");
        });
        let outcome = schedule::run(&machine, seed, Deaths::None, vec![joins, opens]);
        assert_eq!(outcome.finding, None, "seed {seed}");
    }
}
