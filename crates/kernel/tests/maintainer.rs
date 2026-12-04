//! What a maintainer of an index has of the kernel (`docs/design.md`, Derived indexes). A write that says it maintains:
//! its commit is told so with every range it changed, a part of the write rolled back takes the saying with it, its
//! record says it once, and a replay makes it again. And the commit that made a tree, which an index is known by.

use hardwood_format::journal::{Kind, Op};
use hardwood_format::seq::Seq;
use hardwood_kernel::commit::Hold;
use hardwood_kernel::journal::{Journal, LEAST};
use hardwood_kernel::system::System;
use hardwood_kernel::tracked::Ranges;
use hardwood_kernel::tree::At;
use hardwood_sim::machine::{Machine, Process};

const WHICH: [u8; 16] = *b"a database's own";

fn made(machine: &Machine) -> Hold<Process> {
    Hold::make(machine.process(), 4096, WHICH, LEAST, 1).expect("it is made")
}

/// How many times the record of commit `seq` says it maintains.
fn said(machine: &Machine, seq: Seq) -> usize {
    let mut process = machine.process();
    let mut journal = Journal::open(&mut process, WHICH, LEAST).expect("it is found");
    let mut reading = journal.read();
    let mut said = 0;
    while let Some((_, record)) = reading.next(&mut process).expect("it is read") {
        if matches!(record.kind, Kind::Commit { seq: at, .. } if at == seq) {
            said = record.ops().filter(|op| *op == Op::Maintains).count();
        }
    }
    said
}

#[test]
fn a_commit_that_maintains_is_told_so_with_every_range_it_changed() {
    let machine = Machine::new();
    let mut writer = made(&machine);
    let (seen, ()) = writer.transact(|db| db.put(b"delta", b"a", b"1").map(|_| ())).expect("it is committed");
    let (folded, ()) = writer
        .transact(|db| {
            db.delete(b"delta", b"a")?;
            db.put(b"segments", b"1", b"a")?;
            db.maintains()
        })
        .expect("it is committed");
    let (plain, ()) = writer.transact(|db| db.put(b"delta", b"b", b"2").map(|_| ())).expect("it is committed");
    let (undone, ()) = writer
        .transact(|db| {
            db.put(b"delta", b"c", b"3")?;
            let mark = db.savepoint()?;
            db.maintains()?;
            db.rollback(mark)
        })
        .expect("it is committed");
    let changes = writer.changes(seen).expect("they are read").expect("the journal holds them");
    let told: Vec<_> = changes.iter().map(|(seq, changed)| (*seq, changed.maintains())).collect();
    assert_eq!(told, [(folded, true), (plain, false), (undone, false)]);
    let (mut delta, mut segments) = (Ranges::new(), Ranges::new());
    delta.key(b"delta", b"a");
    segments.key(b"segments", b"1");
    assert!(changes[0].1.meets(&delta) && changes[0].1.meets(&segments), "what it changed is told as any commit's");
    assert!(!Ranges::new().maintains(), "a read's ranges never say it");
    assert_eq!(writer.tree().maintains(), Err(hardwood_kernel::tree::Error::NoWrite), "said outside a write");
}

#[test]
fn a_commit_that_maintains_says_it_once_and_a_replay_makes_it_again() {
    let machine = Machine::new();
    let mut writer = made(&machine);
    let (seen, ()) = writer.transact(|db| db.put(b"delta", b"a", b"1").map(|_| ())).expect("it is committed");
    writer.checkpoint().expect("a checkpoint");
    let (folded, ()) = writer
        .transact(|db| {
            db.maintains()?;
            db.put(b"segments", b"1", b"a")?;
            db.maintains()
        })
        .expect("it is committed");
    assert_eq!(said(&machine, folded), 1);
    writer.sync().expect("it is durable");
    let me = writer.system().me();
    drop(writer);
    machine.kill(me);
    for (lock, of) in machine.held_by_the_dead() {
        machine.let_go(lock, of);
    }
    machine.restart(0);
    let mut again = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
    assert_eq!(again.tree().get(At::Newest, b"segments", b"1"), Ok(Some(b"a".to_vec())), "replayed");
    let changes = again.changes(seen).expect("they are read").expect("the journal holds them");
    assert_eq!(changes.iter().map(|(seq, changed)| (*seq, changed.maintains())).collect::<Vec<_>>(), [(folded, true)]);
}

/// A tree is known by the commit that made it: the same once it is written to, named again or swapped; another once it
/// is made again; by the write's own commit inside the write that made it; and none where no tree is. A read of it is
/// met by what makes the tree again.
#[test]
fn a_tree_is_known_by_the_commit_that_made_it() {
    let machine = Machine::new();
    let mut writer = made(&machine);
    let (first, ()) = writer.transact(|db| db.put(b"index", b"k", b"1").map(|_| ())).expect("it is committed");
    let (other, ()) = writer.transact(|db| db.put(b"other", b"k", b"2").map(|_| ())).expect("it is committed");
    writer.transact(|db| db.put(b"index", b"l", b"3").map(|_| ())).expect("it is committed");
    assert_eq!(writer.tree().made(At::Newest, b"index"), Ok(Some(first)));
    writer.tree().track();
    writer.tree().made(At::Newest, b"index").expect("it is read");
    let read = writer.tree().tracked().expect("it was tracked");
    let (again, within) = writer
        .transact(|db| {
            db.drop_tree(b"index")?;
            db.put(b"index", b"k", b"1")?;
            db.made(At::Writing, b"index")
        })
        .expect("it is committed");
    assert_eq!(within, Some(again), "made by the write's own commit");
    assert_eq!(writer.tree().made(At::Newest, b"index"), Ok(Some(again)));
    let changes = writer.changes(first).expect("they are read").expect("the journal holds them");
    assert!(changes.iter().any(|(seq, changed)| *seq == again && changed.meets(&read)), "a read of it is met");
    writer.transact(|db| db.swap(b"index", b"other")).expect("it is committed");
    writer.transact(|db| db.rename(b"other", b"renamed")).expect("it is committed");
    assert_eq!(writer.tree().made(At::Newest, b"index"), Ok(Some(other)));
    assert_eq!(writer.tree().made(At::Newest, b"renamed"), Ok(Some(again)));
    assert_eq!(writer.tree().made(At::Newest, b"other"), Ok(None));
}
