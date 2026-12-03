//! A feed consumer whose commits, or whose own cursor, a recovery lost: what it derived from them is not kept, and
//! it reads again from the cursor the database has.

mod hooked;

use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Durability, Error, Hold};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::System;
use hardwood_kernel::tree::{self, At};
use hardwood_sim::Syncing;
use hardwood_sim::machine::{Machine, Name, Process};

const WHICH: [u8; 16] = *b"a database's own";

fn joined(machine: &Machine) -> Hold<Process> {
    Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out")
}

fn put<S: System>(hold: &mut Hold<S>, key: &[u8]) -> Seq {
    hold.transact(|db| db.put(b"t", key, b"v").map(|_| ())).expect("it is committed").0
}

/// What a consumer stores: what it derived, and its cursor moved.
fn stores(hold: &mut Hold<Process>, derived: &[u8], after: Option<Seq>, to: Seq) -> Result<(), Error> {
    hold.transact(|db| {
        db.put(b"derived", b"it", derived)?;
        db.advance(b"consumer", after, to)
    })
    .map(|_| ())
}

fn cursor(hold: &mut Hold<Process>) -> Option<Seq> {
    hold.catch_up().expect("it follows");
    hold.tree().cursors(At::Newest).expect("read").first().map(|(_, seq)| *seq)
}

fn derived(hold: &mut Hold<Process>) -> Option<Vec<u8>> {
    hold.catch_up().expect("it follows");
    hold.tree().get(At::Newest, b"derived", b"it").unwrap_or(None)
}

/// A failed sync that the system gave up on and let go of, and the recovery after it: every commit that was not
/// durable is lost. The process that recovered.
fn loses(machine: &Machine, mut maker: Hold<Process>, mut writer: Hold<Process>, lost: Seq) -> Hold<Process> {
    machine.sync_as(Syncing::AsLinux);
    machine.refuse_next_sync(Name::Segment(0));
    assert_eq!(writer.sync(), Err(Error::Poisoned));
    machine.sync_as(Syncing::Refused);
    machine.evict(Name::Segment(0));
    maker.recover().expect("it recovers");
    assert_eq!(maker.durable(lost), Ok(Durability::Lost));
    maker
}

#[test]
fn what_was_derived_from_a_lost_commit_is_not_kept() {
    let machine = Machine::new();
    let mut maker = Hold::make(machine.process(), 4096, WHICH, LEAST, 1).expect("it is made");
    let synced = put(&mut maker, b"a");
    maker.sync().expect("it syncs");
    let mut writer = joined(&machine);
    let lost = put(&mut writer, b"lost");
    let read = joined(&machine).changes(synced).expect("read").expect("there");
    assert_eq!(read.last().map(|(seq, _)| *seq), Some(lost), "the consumer read it");
    let mut maker = loses(&machine, maker, writer, lost);
    let mut consumer = joined(&machine);
    let held = consumer.transact(|db| Ok((db.holds(synced)?, db.holds(lost)?))).expect("it is asked").1;
    assert_eq!(held, (true, false), "a write can ask of what its caller read");
    let refused = Error::Tree(tree::Error::NotInHistory { seq: lost });
    assert_eq!(stores(&mut consumer, b"of the lost", None, lost), Err(refused));
    assert_eq!((cursor(&mut consumer), derived(&mut consumer)), (None, None), "the write is given up");
    // It reads again from the cursor there is, and what it is given now is what there is.
    let next = put(&mut maker, b"b");
    let read = consumer.changes(synced).expect("read");
    assert!(read.is_none_or(|read| read.iter().all(|(seq, _)| *seq != lost)));
    assert_eq!(stores(&mut consumer, b"of what there is", None, next), Ok(()));
    assert_eq!((cursor(&mut consumer), derived(&mut consumer)), (Some(next), Some(b"of what there is".to_vec())));
}

#[test]
fn a_consumer_whose_cursor_was_lost_does_not_go_on_from_the_one_it_remembers() {
    let machine = Machine::new();
    let mut maker = Hold::make(machine.process(), 4096, WHICH, LEAST, 1).expect("it is made");
    let synced = put(&mut maker, b"a");
    maker.sync().expect("it syncs");
    // It derives from the durable commit, and what it stores is not durable, and is lost.
    let mut writer = joined(&machine);
    assert_eq!(stores(&mut writer, b"of a", None, synced), Ok(()));
    let remembered = cursor(&mut writer);
    assert_eq!(remembered, Some(synced));
    let lost = put(&mut writer, b"lost");
    let mut maker = loses(&machine, maker, writer, lost);
    let next = put(&mut maker, b"b");
    let mut consumer = joined(&machine);
    assert_eq!((cursor(&mut consumer), derived(&mut consumer)), (None, None), "it was lost");
    let moved = Error::Tree(tree::Error::CursorMoved);
    assert_eq!(stores(&mut consumer, b"of b alone", remembered, next), Err(moved));
    assert_eq!(derived(&mut consumer), None);
    assert_eq!(stores(&mut consumer, b"of a and b", None, next), Ok(()));
}

#[test]
fn of_two_of_one_consumer_only_one_moves_its_cursor() {
    let machine = Machine::new();
    let mut one = Hold::make(machine.process(), 4096, WHICH, LEAST, 1).expect("it is made");
    let mut two = joined(&machine);
    let first = put(&mut one, b"a");
    let moved = Error::Tree(tree::Error::CursorMoved);
    assert_eq!(stores(&mut one, b"one", None, first), Ok(()));
    assert_eq!(stores(&mut two, b"two", None, first), Err(moved), "both read it as not there");
    let second = put(&mut one, b"b");
    assert_eq!(stores(&mut two, b"two", Some(first), second), Ok(()));
    assert_eq!(stores(&mut one, b"one", Some(first), second), Err(moved), "both read it at the first");
    assert_eq!((cursor(&mut one), derived(&mut one)), (Some(second), Some(b"two".to_vec())));
    // Each consumer's is its own.
    one.transact(|db| db.advance(b"another", None, first)).expect("it is committed");
}

/// Of the write's epoch, every commit up to the write itself; of one before it, those up to where it ended; and none
/// of an epoch that never was, or that is not yet.
#[test]
fn a_cursor_is_put_at_commits_of_the_write_s_history_and_at_no_other() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), 4096, WHICH, LEAST, 1).expect("it is made");
    put(&mut hold, b"a");
    let ended = put(&mut hold, b"b");
    hold.sync().expect("it syncs");
    drop(hold);
    machine.restart(0);
    let mut hold = Hold::open(machine.process(), WHICH, LEAST).expect("it is recovered");
    put(&mut hold, b"c");
    let epoch = hold.lock_file().committed().epoch();
    for seq in [ended, Seq::NONE] {
        assert_eq!(hold.tree().holds(seq), Err(tree::Error::NoWrite), "it is asked of a write");
    }
    assert!(epoch > ended.epoch(), "another session");
    // What a write holds is what it puts a cursor at.
    let mut at = |seq: Seq| {
        let moved = hold.transact(|db| db.advance(&seq.to_bytes(), None, seq)).map(|_| ());
        let held = hold.transact(|db| db.holds(seq)).expect("it is asked").1;
        assert_eq!(held, moved.is_ok(), "{seq:?}");
        moved
    };
    assert_eq!(at(Seq::NONE), Ok(()), "before any commit");
    let refused = |seq| Err(Error::Tree(tree::Error::NotInHistory { seq }));
    assert_eq!(at(ended), Ok(()), "the last of the epoch before");
    assert_eq!(at(Seq::new(ended.epoch(), 1)), Ok(()));
    let past = Seq::new(ended.epoch(), ended.place() + 1);
    assert_eq!(at(past), refused(past), "one past where it ended");
    let never = Seq::new(epoch + 1, 1);
    assert_eq!(at(never), refused(never), "of an epoch that is not yet");
    assert_eq!(at(Seq::new(epoch, 1)), Ok(()));
    let ahead = Seq::new(epoch, 1000);
    assert_eq!(at(ahead), refused(ahead), "not made yet");
    let (own, seq) = hold
        .transact(|db| {
            let seq = db.seq(At::Writing)?;
            db.advance(b"own", None, seq).map(|()| seq)
        })
        .expect("a write's own number is of its history");
    assert_eq!(own, seq);
    let next = Seq::new(epoch, own.place() + 2);
    assert_eq!(hold.transact(|db| db.advance(b"next", None, next)).map(|_| ()), refused(next), "the one after it");
}

/// A cursor moved twice in one write is moved the second time from where the first left it.
#[test]
fn a_cursor_is_moved_from_where_the_write_has_it() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), 4096, WHICH, LEAST, 1).expect("it is made");
    let (first, second) = (put(&mut hold, b"a"), put(&mut hold, b"b"));
    let moved = Error::Tree(tree::Error::CursorMoved);
    let twice = |hold: &mut Hold<Process>, after: Option<Seq>| {
        hold.transact(|db| {
            db.advance(b"consumer", None, first)?;
            db.advance(b"consumer", after, second)
        })
        .map(|_| ())
    };
    assert_eq!(twice(&mut hold, None), Err(moved));
    assert_eq!(cursor(&mut hold), None, "the write is given up");
    assert_eq!(twice(&mut hold, Some(first)), Ok(()));
    assert_eq!(cursor(&mut hold), Some(second));
}

/// A session that comes to need a recovery, or is recovered, as a process reads its journal: what it read is not
/// given, and it finds out.
#[test]
fn commits_read_as_the_session_fails_are_not_given() {
    use std::cell::{Cell, RefCell};

    use crate::hooked::{Call, Hooked};
    for recovered in [false, true] {
        let machine = Machine::new();
        let mut maker = Hold::make(machine.process(), 4096, WHICH, LEAST, 1).expect("it is made");
        let seen = put(&mut maker, b"a");
        put(&mut maker, b"b");
        let maker = RefCell::new(maker);
        let armed = Cell::new(false);
        let hooked = Hooked::new(machine.process(), |call| {
            if call == Call::Opened && armed.replace(false) {
                let mut maker = maker.borrow_mut();
                maker.lock_file().poison();
                if recovered {
                    maker.recover().expect("it recovers");
                }
            }
        });
        let mut reading = Hold::join(hooked, WHICH, LEAST, 1).expect("it is joined");
        assert!(reading.changes(seen).expect("read").is_some());
        armed.set(true);
        let refused = if recovered { Error::Expired } else { Error::Poisoned };
        assert_eq!(reading.changes(seen), Err(refused));
    }
}
