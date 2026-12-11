//! Readers over the simulated machine: a reader reads its snapshot whole whatever is committed after it, by a slot
//! that holds it; a writer gives a starting reader the newest commit; a reader behind the newest is marked expired
//! once its lease has run out, and then reads nothing; and what a snapshot reads is let out at its own commit's
//! durability.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Durability, Error, Hold};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::readers::{self, Slot};
use hardwood_kernel::system::{File, How, Lock, Shared, System};
use hardwood_kernel::tree::At;
use hardwood_sim::machine::{Machine, Process};
use hardwood_sim::schedule::{self, Deaths, Part};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;
const ALL: (std::ops::Bound<Vec<u8>>, std::ops::Bound<Vec<u8>>) =
    (std::ops::Bound::Unbounded, std::ops::Bound::Unbounded);

type Rows = Vec<(Vec<u8>, Vec<u8>)>;

fn scan(
    db: &mut hardwood_kernel::tree::Db<impl hardwood_kernel::system::File>,
) -> Result<Rows, hardwood_kernel::tree::Error> {
    match db.scan(At::Newest, b"t", &ALL, false, usize::MAX) {
        Err(hardwood_kernel::tree::Error::NoSuchTree) => Ok(Vec::new()),
        rows => rows,
    }
}

/// Commit `n`: every row written again with values of its own, so that each commit stops using the pages of the one
/// before and they are free to be reused once nothing holds it.
fn rewrite<S: System>(hold: &mut Hold<S>, n: u8) -> Seq {
    let (seq, ()) = hold
        .transact(|db| {
            for key in 0..24u8 {
                db.put(b"t", &[key], &[n; 200])?;
            }
            Ok(())
        })
        .expect("it is committed");
    seq
}

fn rows_of(n: u8) -> Rows {
    (0..24u8).map(|key| (vec![key], vec![n; 200])).collect()
}

#[test]
fn a_reader_reads_its_snapshot_whole_whatever_is_committed_after_it() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let first = rewrite(&mut hold, 1);
    let mut reader = hold.read().expect("it starts");
    assert_eq!((reader.held(), reader.seq()), (first, first));
    // The root it follows is the root as its parent would say it, found from the root word and the page alone: its
    // page, its checksum, its stamp and how many levels are under it. How many trees it names and their entries' hash
    // are of every row under it, and a reader does not turn the root into rows to have them (R5).
    let root = hold.tree().root(At::Newest).expect("it is read").expect("there is a tree");
    let read = reader.read(|db| db.root(At::Newest)).expect("it is read").expect("there is a tree");
    let said =
        |root: &hardwood_kernel::tree::Root| (root.child.page, root.child.checksum, root.child.stamp, root.height);
    assert_eq!(said(&read), said(&root));
    assert_eq!((read.child.count, read.child.hash), (0, [0; 16]));
    for n in 2..12 {
        rewrite(&mut hold, n);
        assert_eq!(reader.read(scan), Ok(rows_of(1)), "after commit {n}");
    }
    let grown = machine.process().data().expect("it is there").len();
    drop(reader);
    // Let go, what it held is reused: the file stops growing.
    for n in 12..24 {
        rewrite(&mut hold, n);
    }
    let mut late = hold.read().expect("it starts");
    assert_eq!(late.read(scan), Ok(rows_of(23)));
    assert_eq!(machine.process().data().expect("it is there").len(), grown, "pages it held are used again");
}

/// A reader that reads nothing until many commits later reads its snapshot from the file, not from what it had
/// read: what its slot holds is what keeps those pages from being used again.
#[test]
fn a_reader_that_first_reads_after_later_commits_reads_its_snapshot() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    rewrite(&mut hold, 1);
    let mut reader = hold.read().expect("it starts");
    for n in 2..16 {
        rewrite(&mut hold, n);
    }
    assert_eq!(reader.read(scan), Ok(rows_of(1)));
}

#[test]
fn a_reader_behind_the_newest_whose_lease_has_run_out_is_expired_and_reads_nothing() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    hold.set_lease(1_000);
    rewrite(&mut hold, 1);
    // Well after the clock's start, so that a lease timed from anything but the reader's start is seen.
    machine.advance(5_000);
    let mut reader = hold.read().expect("it starts");
    // Within its lease it is held, behind the newest or not.
    rewrite(&mut hold, 2);
    machine.advance(999);
    rewrite(&mut hold, 3);
    assert_eq!(reader.read(scan), Ok(rows_of(1)));
    // Past it, the next look marks it, and its next read is refused, whatever it found.
    machine.advance(1);
    rewrite(&mut hold, 4);
    assert_eq!(reader.read(scan), Err(Error::Expired));
    drop(reader);
    // A reader at the newest is not marked however long it holds it.
    let mut newest = hold.read().expect("it starts");
    machine.advance(10_000);
    hold.sync().expect("it syncs");
    assert_eq!(newest.read(scan), Ok(rows_of(4)));
}

/// A kept reader is never marked, behind the newest commit and however long it holds its snapshot, where one with a
/// lease beside it is; and once it ends what it held is used again.
#[test]
fn a_kept_reader_is_never_expired_and_what_it_holds_is_used_again_once_it_ends() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    hold.set_lease(1_000);
    rewrite(&mut hold, 1);
    machine.advance(5_000);
    let mut kept = hold.read_kept().expect("it starts");
    let mut leased = hold.read().expect("it starts");
    for n in 2..40 {
        machine.advance(2_000);
        rewrite(&mut hold, n);
    }
    assert_eq!(leased.read(scan), Err(Error::Expired), "one with a lease");
    assert_eq!(kept.read(scan), Ok(rows_of(1)), "the kept one");
    drop((kept, leased));
    let grown = machine.process().data().expect("it is there").len();
    for n in 40..80 {
        rewrite(&mut hold, n);
    }
    assert_eq!(machine.process().data().expect("it is there").len(), grown, "pages it held are used again");
}

/// A kept reader that a writer gave its snapshot as it started is kept from then on: a writer's look, however late
/// and however short a lease it gives, leaves it holding what it was given.
#[test]
fn a_kept_reader_given_its_snapshot_is_never_marked() {
    let machine = Machine::new();
    let mut process = machine.process();
    let me = process.me();
    // A process's own file is there once it holds its own lock, as every process that attaches does.
    process.lock(Lock::Own, How::Exclusive, true).expect("it is taken");
    let slots = process.slots(me, 0, readers::WORDS).expect("asked").expect("made");
    let (loaded, given, newest) = (Seq::new(1, 3), Seq::new(1, 4), Seq::new(1, 9));
    let give = |slots: &dyn Shared| {
        let _ = slots.swap(0, Slot::Pending.word(), Slot::Given(given).word());
        loaded
    };
    assert_eq!(readers::start(&slots, 0, readers::KEPT, || give(&slots)), readers::Started::Holding(given));
    assert_eq!(readers::look(&mut process, 1, newest, u64::MAX - 1, 0), Ok(Some(given)));
    assert_eq!(Slot::read(slots.load(0), newest), Slot::Holding(given));
    // One with a lease, looked at as late, is marked.
    assert_eq!(readers::start(&slots, 0, 7, || loaded), readers::Started::Holding(loaded));
    assert_eq!(readers::look(&mut process, 1, newest, u64::MAX - 1, 0), Ok(None));
    assert_eq!(Slot::read(slots.load(0), newest), Slot::Expired);
}

/// A session poisoned, or a recovery run with the process attached (its generation moved): its readers are
/// expired, and it neither starts a read nor writes, being expired itself.
#[test]
fn a_reader_of_an_ended_session_is_expired() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    rewrite(&mut hold, 1);
    let mut reader = hold.read().expect("it starts");
    let mut kept = hold.read_kept().expect("it starts");
    let generation = hold.lock_file().generation();
    hold.lock_file().poison();
    assert_eq!(reader.read(scan), Err(Error::Expired));
    assert_eq!(kept.read(scan), Err(Error::Expired), "a kept read too");
    assert_eq!(hold.read().map(|_| ()), Err(Error::Poisoned));
    // Recovered by another, the generation one more: this process attached under the one before.
    hold.lock_file().recovered(generation);
    assert_eq!(reader.read(scan), Err(Error::Expired));
    assert_eq!(hold.read().map(|_| ()), Err(Error::Expired));
    assert_eq!(hold.transact(|db| db.put(b"t", b"k", b"v")).map(|_| ()), Err(Error::Expired));
    // A process that attaches now reads and writes.
    drop((reader, kept, hold));
    let mut again = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    assert!(again.read().is_ok());
    rewrite(&mut again, 2);
}

/// A slot a writer finds pending it gives the newest commit, and the reader takes it; a slot given whose reader
/// stalls a lease before taking it is marked expired, and the reader begins again.
#[test]
fn a_writer_gives_a_starting_reader_the_newest_commit() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    hold.set_lease(1_000);
    let first = rewrite(&mut hold, 1);
    // A reader in another process, stopped between its mark and its swap.
    let mut process = machine.process();
    let me = process.me();
    // A process's own file is there once it holds its own lock, as every process that attaches does.
    process.lock(Lock::Own, How::Exclusive, true).expect("it is taken");
    let slots = process.slots(me, 0, readers::WORDS).expect("asked").expect("made");
    // Its block made and added for, before a slot in it is marked, as every process's reader does.
    hold.lock_file().join_members();
    slots.store(1, 0);
    slots.store(0, Slot::Pending.word());
    let second = rewrite(&mut hold, 2);
    assert_eq!(Slot::read(slots.load(0), second), Slot::Given(first), "given what was newest at the look");
    slots.store(0, Slot::Pending.word());
    slots.store(1, 0);
    rewrite(&mut hold, 3);
    // Given and not taken for a lease, it is marked, and the reader begins again.
    machine.advance(1_000);
    rewrite(&mut hold, 4);
    assert_eq!(Slot::read(slots.load(0), second), Slot::Expired);
}

/// A reader whose slot a writer gives a snapshot between its mark and its swap has its own swap refused, and takes
/// what it was given, timing its lease from then; one whose slot the writer marks expired before it takes it begins
/// again. The writer's steps are made here inside the reader's load of the committed number.
#[test]
fn a_reader_takes_what_it_was_given_or_begins_again() {
    let machine = Machine::new();
    let mut process = machine.process();
    let me = process.me();
    // A process's own file is there once it holds its own lock, as every process that attaches does.
    process.lock(Lock::Own, How::Exclusive, true).expect("it is taken");
    let slots = process.slots(me, 0, readers::WORDS).expect("asked").expect("made");
    let (loaded, given) = (Seq::new(1, 3), Seq::new(1, 4));
    let give = |slots: &dyn Shared| {
        let _ = slots.swap(0, Slot::Pending.word(), Slot::Given(given).word());
        loaded
    };
    assert_eq!(readers::start(&slots, 0, 7, || give(&slots)), readers::Started::Holding(given));
    assert_eq!((Slot::read(slots.load(0), given), slots.load(1)), (Slot::Holding(given), 7));
    let expire = |slots: &dyn Shared| {
        let _ = give(slots);
        slots.store(0, Slot::Expired.word());
        loaded
    };
    assert_eq!(readers::start(&slots, 0, 9, || expire(&slots)), readers::Started::Again);
    // Left alone, it holds what it loaded.
    assert_eq!(readers::start(&slots, 0, 11, || loaded), readers::Started::Holding(loaded));
    assert_eq!((Slot::read(slots.load(0), given), slots.load(1)), (Slot::Holding(loaded), 11));
}

/// A process's readers each have a slot of their own, and each reads its own snapshot.
#[test]
fn a_process_s_readers_each_hold_their_own_snapshot() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    rewrite(&mut hold, 1);
    let mut older = hold.read().expect("it starts");
    rewrite(&mut hold, 2);
    let mut newer = hold.read().expect("it starts");
    for n in 3..8 {
        rewrite(&mut hold, n);
        assert_eq!((older.read(scan), newer.read(scan)), (Ok(rows_of(1)), Ok(rows_of(2))), "after commit {n}");
    }
    assert!(format!("{older:?}").contains("held"));
}

/// Readers and a writer in processes of their own, in every order a seed draws: each read is of exactly the rows of
/// the commit its snapshot is of, or is refused as expired.
#[test]
fn every_read_is_of_its_snapshot_whatever_the_order() {
    let (mut reads, mut given, mut expired) = (0, 0, 0);
    for seed in 0..48 {
        let machine = Machine::new();
        let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        let mut written = BTreeMap::from([(rewrite(&mut maker, 0), rows_of(0))]);
        drop(maker);
        let commits = Arc::new(Mutex::new(BTreeMap::new()));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut parts: Vec<Part> = Vec::new();
        let done = Arc::new(AtomicBool::new(false));
        let (into, writing) = (Arc::clone(&commits), Arc::clone(&done));
        parts.push(Box::new(move |process: &mut Process| {
            let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
            hold.set_lease(5);
            for n in 1..30 {
                let seq = rewrite(&mut hold, n);
                into.lock().expect("held").insert(seq, rows_of(n));
            }
            writing.store(true, Ordering::SeqCst);
        }));
        for _ in 0..2 {
            let (into, writing) = (Arc::clone(&seen), Arc::clone(&done));
            parts.push(Box::new(move |process: &mut Process| {
                let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
                // Reading for as long as the writer writes, and a little after.
                for _ in 0..200 {
                    if writing.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(mut reader) = hold.read() else { continue };
                    // A second beside it, which has no tree left for it and reads its root from the file, where
                    // the first is the tree the reader before it left if its slot holds that tree's commit (R12):
                    // both ways of beginning are run in every order.
                    let mut beside = hold.read().ok();
                    // A snapshot read more than once, so that commits and the clock pass while it is held and some
                    // are expired: read three times, none were once a second snapshot opened no data file.
                    for _ in 0..4 {
                        for reader in core::iter::once(&mut reader).chain(beside.as_mut()) {
                            let read = reader.read(scan);
                            into.lock().expect("held").push((reader.held(), reader.seq(), read));
                        }
                    }
                }
            }));
        }
        let outcome = schedule::run(&machine, seed, Deaths::None, parts);
        assert_eq!(outcome.finding, None, "seed {seed}");
        written.extend(commits.lock().expect("held").clone());
        for (held, seq, read) in seen.lock().expect("held").iter() {
            assert!(held <= seq, "seed {seed}: holds {held:?} and reads {seq:?}");
            match read {
                Ok(rows) => {
                    assert_eq!(Some(rows), written.get(seq), "seed {seed}: {seq:?}");
                    reads += 1;
                    given += usize::from(held != seq);
                }
                Err(Error::Expired) => expired += 1,
                Err(other) => panic!("seed {seed}: {other:?}"),
            }
        }
    }
    // Some reads are of a root newer than the number their slot holds, and some readers are expired: at least ten,
    // so that a change that takes a call to the system out of a read shows here as fewer expired, before it shows as
    // none (23 at 2c6603b; 136, and 768 of a newer root, with a second snapshot beside each).
    assert!(reads > 0 && given > 0 && expired >= 10, "{reads} reads, {given} of a newer root, {expired} expired");
    eprintln!(
        "readers: {reads} reads of their snapshots, {given} of a root newer than the number held, {expired} expired"
    );
}

/// What a snapshot read is let out once its own commit is durable: the commit its root is of.
#[test]
fn a_snapshot_is_let_out_at_its_own_commit_s_durability() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let seq = rewrite(&mut hold, 1);
    let reader = hold.read().expect("it starts");
    assert_eq!(reader.seq(), seq);
    assert_eq!(hold.durable(reader.seq()), Ok(Durability::NotYet));
    hold.sync().expect("it syncs");
    assert_eq!(hold.durable(reader.seq()), Ok(Durability::Durable));
}
