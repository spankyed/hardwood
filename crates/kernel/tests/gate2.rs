//! Faults the simulations of gate 2 found, each made to happen.

mod hooked;

use std::cell::{Cell, RefCell};

use hardwood_format::journal::Kind;
use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Durability, Error, Hold};
use hardwood_kernel::journal::{Journal, LEAST};
use hardwood_kernel::system::{File, Lock, System};
use hardwood_kernel::tree::At;
use hardwood_sim::Syncing;
use hardwood_sim::machine::{Machine, Name, Process};
use hardwood_sim::schedule::{self, Deaths, Ended, Part};

use crate::hooked::{Call, Hooked};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;

fn joined(machine: &Machine) -> Hold<Process> {
    Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out")
}

fn put<S: System>(hold: &mut Hold<S>, n: u8, size: usize) -> Seq {
    hold.transact(|db| db.put(b"t", &[n], &vec![n; size]).map(|_| ())).expect("it is committed").0
}

/// A writer that dies at `call` of a commit of `values` values of 600 KiB each, its locks let go: whether it died.
fn dies(machine: &Machine, call: u64, values: u8) -> bool {
    dies_writing(machine, call, values, 600 << 10)
}

/// A writer that dies at `call` of a commit of `values` values of `size` bytes each, its locks let go: whether it died.
fn dies_writing(machine: &Machine, call: u64, values: u8, size: usize) -> bool {
    let part: Part = Box::new(move |process: &mut Process| {
        let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
        hold.transact(|db| (0..values).try_for_each(|n| db.put(b"x", &[n], &vec![n; size]).map(|_| ())))
            .expect("it is committed");
    });
    let outcome = schedule::run(machine, 1, Deaths::At { nth: 0, call }, vec![part]);
    for (lock, process) in machine.held_by_the_dead() {
        machine.let_go(lock, process);
    }
    matches!(outcome.ended.values().next(), Some(Ended::Died(_)))
}

/// The newest commit whose record is whole in the journal, as a process that opens it now reads it.
fn newest_whole(machine: &Machine) -> Seq {
    let mut process = machine.process();
    let mut journal = Journal::open(&mut process, WHICH, LEAST).expect("it is found");
    let mut reading = journal.read();
    let mut newest = Seq::NONE;
    while let Some((_, record)) = reading.next(&mut process).expect("it is read") {
        if let Kind::Commit { seq, .. } = record.kind {
            newest = newest.max(seq);
        }
    }
    newest
}

/// A process that attached before the segments were made syncs, and checkpoints, across them.
#[test]
fn a_process_syncs_and_checkpoints_across_segments_made_after_it_attached() {
    for checkpoint in [false, true] {
        let machine = Machine::new();
        let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        put(&mut maker, 1, 10);
        let mut idle = joined(&machine);
        let mut last = Seq::NONE;
        for n in 0..5 {
            last = put(&mut maker, n, 600 << 10);
        }
        assert!(maker.journal().tail().segment > idle.journal().tail().segment + 1);
        match checkpoint {
            true => assert_eq!(idle.checkpoint(), Ok(Some(last))),
            false => assert_eq!(idle.sync(), Ok(last)),
        }
        assert!(!idle.lock_file().generation().poisoned);
        assert_eq!(idle.lock_file().durable(), last);
        machine.restart(0);
        let opened = Hold::open(machine.process(), WHICH, LEAST).expect("it recovers");
        assert_eq!(opened.lock_file().committed(), last, "what it made durable is there");
    }
}

/// A dead writer's commit is made exactly when its records are whole, by a process that attached before the segments
/// they lie in were made.
#[test]
fn a_process_mends_a_commit_in_segments_made_after_it_attached() {
    let (mut made, mut not) = (0, 0);
    for call in 0.. {
        let machine = Machine::new();
        let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        let before = put(&mut maker, 1, 10);
        let mut idle = joined(&machine);
        if !dies(&machine, call, 4) {
            break;
        }
        let whole = newest_whole(&machine);
        assert_eq!(idle.catch_up(), Ok(whole.max(before)), "died at call {call}");
        assert!(!idle.lock_file().generation().poisoned);
        let there = idle.tree().get(At::Newest, b"x", &[3]).unwrap_or(None).is_some();
        assert_eq!(there, whole > before, "died at call {call}");
        made += usize::from(there);
        not += usize::from(!there);
        let next = put(&mut idle, 9, 10);
        assert_eq!(idle.sync(), Ok(next));
    }
    assert!(made > 0 && not > 0, "{made} made, {not} not");
}

/// A process that mends a dead writer's commit, opening as it does the segments it lies in, vouches for none of it: the
/// write-back of those segments failed, and was told to nobody living.
#[test]
fn what_a_process_mends_in_segments_it_opens_it_does_not_vouch_for() {
    let mut mended = 0;
    for call in 0.. {
        let mut died = false;
        for seed in 0..4 {
            let machine = Machine::new();
            machine.draw_from(seed);
            let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
            put(&mut maker, 1, 10);
            maker.sync().expect("it is synced");
            let mut idle = joined(&machine);
            idle.catch_up().expect("it follows");
            put(&mut maker, 2, 600 << 10);
            let before = put(&mut maker, 3, 600 << 10);
            let segment = maker.journal().tail().segment;
            assert!(segment > idle.journal().tail().segment);
            died = dies_writing(&machine, call, 1, 64 << 10);
            if newest_whole(&machine) == before || !died {
                break;
            }
            mended += 1;
            let me = maker.system().me();
            machine.kill(me);
            for (lock, process) in machine.held_by_the_dead() {
                machine.let_go(lock, process);
            }
            // The one whose sync failed dies before it says so.
            let mut syncs = machine.process();
            machine.sync_as(Syncing::AsLinux);
            machine.refuse_next_sync(Name::Segment(segment));
            let mut told = syncs.segment(segment, false).expect("it is asked").expect("it is there");
            assert!(told.sync().is_err());
            machine.sync_as(Syncing::Refused);
            machine.kill(syncs.me());
            let durable = idle.sync().unwrap_or_else(|failed| panic!("died at call {call}: {failed:?}"));
            assert!(durable > before, "died at call {call}: it was whole");
            machine.evict(Name::Segment(segment));
            machine.restart(seed);
            let opened = Hold::open(machine.process(), WHICH, LEAST).expect("it recovers");
            assert!(opened.lock_file().committed() >= durable, "died at call {call}: {durable:?} was durable");
        }
        if !died {
            break;
        }
    }
    assert!(mended > 8, "{mended}");
}

/// A recovery's tail is where the last transaction ended, and not past the records of one its writer did not finish:
/// they are written over.
#[test]
fn a_recovery_writes_over_the_records_of_a_transaction_not_finished() {
    let mut unfinished = 0;
    for call in 0.. {
        let machine = Machine::new();
        let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        let before = put(&mut maker, 1, 10);
        let lock = maker.lock_file();
        let tail = lock.words(lock.state().in_use).tail;
        if !dies(&machine, call, 4) {
            break;
        }
        // Everybody is gone, and the machine is not: what was written is there.
        let me = maker.system().me();
        machine.kill(me);
        for (lock, process) in machine.held_by_the_dead() {
            machine.let_go(lock, process);
        }
        let mut opened = Hold::open(machine.process(), WHICH, LEAST).expect("it recovers");
        let lock = opened.lock_file();
        if lock.committed() == before {
            assert_eq!(lock.words(lock.state().in_use).tail, tail, "died at call {call}");
            unfinished += 1;
        }
        let committed = lock.committed();
        let next = put(&mut opened, 9, 10);
        assert_eq!(opened.sync(), Ok(next));
        drop(opened);
        machine.restart(call);
        let mut again = Hold::open(machine.process(), WHICH, LEAST).expect("it recovers again");
        assert_eq!(again.lock_file().committed(), next, "died at call {call}");
        let there = again.tree().get(At::Newest, b"x", &[3]).unwrap_or(None).is_some();
        assert_eq!(there, committed > before, "died at call {call}");
    }
    assert!(unfinished > 10, "{unfinished}");
}

/// A process that joins while the session's epoch is pending, nothing having been written in it, answers a number of
/// an epoch before by where that epoch ended, and not by the durable number.
#[test]
fn a_lost_commit_is_answered_lost_by_a_process_that_joined_as_the_epoch_was_pending() {
    // A loss of power that takes the commit nothing synced, and leaves the one before.
    let (machine, kept, lost, mut hold) = (0..64)
        .find_map(|seed| {
            let machine = Machine::new();
            let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
            let kept = put(&mut hold, 1, 10);
            hold.sync().expect("it syncs");
            let lost = put(&mut hold, 2, 10);
            drop(hold);
            machine.restart(seed);
            let hold = Hold::open(machine.process(), WHICH, LEAST).expect("it recovers");
            (hold.lock_file().committed() == kept).then_some((machine, kept, lost, hold))
        })
        .expect("one of them takes it");
    // That session begins its epoch, and is durable; and is gone.
    put(&mut hold, 3, 10);
    hold.sync().expect("it syncs");
    assert_eq!((hold.durable(kept), hold.durable(lost)), (Ok(Durability::Durable), Ok(Durability::Lost)));
    // A record after carries the durable number, which the next session has it from.
    put(&mut hold, 5, 10);
    hold.sync().expect("it syncs");
    drop(hold);
    machine.restart(0);
    let mut recovered = Hold::open(machine.process(), WHICH, LEAST).expect("it recovers");
    assert!(recovered.lock_file().pending_epoch().is_some());
    let mut opened = Hold::open(machine.process(), WHICH, LEAST).expect("it joins");
    let mut joins = joined(&machine);
    for hold in [&mut recovered, &mut opened, &mut joins] {
        assert_eq!((hold.durable(kept), hold.durable(lost)), (Ok(Durability::Durable), Ok(Durability::Lost)));
    }
    // And once it is begun, by another of them.
    let next = put(&mut joins, 4, 10);
    for hold in [&mut recovered, &mut opened, &mut joins] {
        assert_eq!((hold.durable(kept), hold.durable(lost)), (Ok(Durability::Durable), Ok(Durability::Lost)));
        assert_eq!(hold.durable(next), Ok(Durability::NotYet));
    }
}

/// A process that opens a session to be recovered, and finds another has recovered it as it waited, is of the session
/// as it is now: it is not told it has expired, having just come.
#[test]
fn an_opener_that_waited_as_another_recovered_is_not_expired() {
    let machine = Machine::new();
    let maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let maker = RefCell::new(maker);
    put(&mut *maker.borrow_mut(), 1, 10);
    maker.borrow().lock_file().poison();
    // Its first asking of the recovery lock is to open; its second, to recover, finds it taken and waits.
    let asked = Cell::new(0);
    let hooked = Hooked::new(machine.process(), |call| {
        if matches!(call, Call::Locking(Lock::Recovery, _)) {
            asked.set(asked.get() + 1);
            if asked.get() == 2 {
                // A sync fails meanwhile, which every descriptor open then is told of: the opener's are too, and the
                // session that is recovered is not theirs to poison again.
                use hardwood_kernel::system::File;
                let mut segment = machine.process().segment(0, false).expect("asked").expect("there");
                machine.refuse_next_sync(Name::Segment(0));
                assert!(segment.sync().is_err());
                maker.borrow_mut().recover().expect("it recovers");
            }
        }
    });
    let mut opened = Hold::open(hooked, WHICH, LEAST).expect("it is open");
    assert_eq!(asked.get(), 2);
    let next = put(&mut opened, 2, 10);
    assert_eq!(opened.sync(), Ok(next));
    assert!(!opened.lock_file().generation().poisoned);
}

/// What a writer finds damaged in a session that has come to need a recovery, or has had one, it answers as that: what
/// it read is of pages the system gave up on. In a session that is well, damage is damage.
#[test]
fn a_writer_that_reads_a_dropped_page_answers_what_became_of_the_session() {
    use hardwood_kernel::system::File;
    for (becomes, wanted) in [(0, None), (1, Some(Error::Poisoned)), (2, Some(Error::Expired))] {
        let machine = Machine::new();
        let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        put(&mut maker, 1, 100);
        let mut writer = joined(&machine);
        writer.catch_up().expect("it follows");
        let root = writer.tree().root(At::Newest).expect("there").expect("it has trees").child.page.get();
        let mut data = machine.process().data().expect("there");
        let mut was = vec![0; PAGE as usize];
        data.copy_out(root * u64::from(PAGE), &mut was).expect("read");
        let answer = writer.transact(|db| {
            db.forget();
            data.write(root * u64::from(PAGE) + 200, &[0xEE; 64]).expect("written");
            if becomes > 0 {
                maker.lock_file().poison();
            }
            if becomes > 1 {
                data.write(root * u64::from(PAGE), &was).expect("written");
                maker.lock_file().recovered(maker.lock_file().generation());
                data.write(root * u64::from(PAGE) + 200, &[0xEE; 64]).expect("written");
            }
            db.get(At::Newest, b"t", &[1]).map(|_| ())
        });
        match wanted {
            Some(wanted) => assert_eq!(answer, Err(wanted)),
            None => assert!(matches!(answer, Err(Error::Tree(_))), "{answer:?}"),
        }
    }
}

/// A seal that names a segment that is not there ends a reading: what it would have led to was never written into.
#[test]
fn a_reading_ends_at_a_seal_whose_next_segment_is_not_there() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let first = put(&mut hold, 1, 600 << 10);
    put(&mut hold, 2, 600 << 10);
    assert!(hold.journal().tail().segment > 0);
    let mut process = machine.process();
    for number in process.segments().expect("listed").into_iter().filter(|number| *number > 0) {
        process.delete_segment(number).expect("deleted");
    }
    assert_eq!(newest_whole(&machine), first);
}

/// A commit whose append was refused is of an unknown outcome, and says so, though its session is to be recovered for
/// it: only what was read is answered as what became of the session.
#[test]
fn a_commit_of_unknown_outcome_says_so_in_the_session_it_poisoned() {
    let mut unknown = 0;
    for after in 0..40 {
        let machine = Machine::new();
        let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        put(&mut hold, 1, 10);
        machine.refuse_after(|name| matches!(name, Name::Segment(_)), Some(after));
        let answer = hold.transact(|db| db.put(b"t", &[2], b"v").map(|_| ()));
        machine.refuse_after(|_| false, None);
        if hold.lock_file().generation().poisoned {
            assert_eq!(answer.map(|_| ()), Err(Error::Unknown), "refused after {after}");
            unknown += 1;
        }
    }
    assert!(unknown > 0);
}
