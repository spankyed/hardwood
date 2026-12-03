//! Recovery with processes attached, over the simulated machine: a sync that fails poisons the session, and while
//! the flag is set nothing is read or committed; one process recovers, appending again what the system may have
//! given up on and beginning a new epoch, synced; the generation moves, and every other process is expired until it
//! attaches again; and a recovery that dies at any step is finished by the next.

use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Durability, Error, Hold};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::tree::At;
use hardwood_sim::Syncing;
use hardwood_sim::machine::{Machine, Name, Process};
use hardwood_sim::schedule::{self, Deaths, Ended, Part};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;
const ALL: (std::ops::Bound<Vec<u8>>, std::ops::Bound<Vec<u8>>) =
    (std::ops::Bound::Unbounded, std::ops::Bound::Unbounded);

type Rows = Vec<(Vec<u8>, Vec<u8>)>;

fn rows(hold: &mut Hold<Process>) -> Rows {
    hold.catch_up().expect("it follows");
    match hold.tree().scan(At::Newest, b"t", &ALL, false, usize::MAX) {
        Err(hardwood_kernel::tree::Error::NoSuchTree) => Vec::new(),
        rows => rows.expect("it is read"),
    }
}

/// A database made, one commit synced, and three more by a second process; then the second's sync fails as Linux
/// fails one. Say the two holds, every commit's number, and the rows after the last.
fn failed() -> (Machine, Hold<Process>, Hold<Process>, Vec<Seq>, Rows) {
    let machine = Machine::new();
    let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let mut seqs = vec![maker.transact(|db| db.put(b"t", b"a", &[1; 300])).expect("it is committed").0];
    maker.sync().expect("it syncs");
    let mut writer = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    for n in 0..3u8 {
        seqs.push(writer.transact(|db| db.put(b"t", &[b'b' + n], &[n; 300])).expect("it is committed").0);
    }
    let after = rows(&mut writer);
    machine.sync_as(Syncing::AsLinux);
    machine.refuse_next_sync(Name::Segment(0));
    assert_eq!(writer.sync(), Err(Error::Poisoned));
    machine.sync_as(Syncing::Refused);
    (machine, maker, writer, seqs, after)
}

#[test]
fn a_process_recovers_the_session_and_every_other_is_expired_until_it_attaches_again() {
    let (machine, mut maker, mut writer, seqs, after) = failed();
    let generation = maker.lock_file().generation();
    assert!(generation.poisoned);
    // While the flag is set nothing is read or committed, by any process.
    assert_eq!(maker.transact(|db| db.put(b"t", b"x", b"y")).map(|_| ()), Err(Error::Poisoned));
    assert_eq!(maker.read().map(|_| ()), Err(Error::Poisoned));
    // One recovers: the new epoch's commit, synced, durable.
    let epoch = maker.recover().expect("it recovers");
    assert_eq!(epoch, Seq::new(2, 1));
    let lock = maker.lock_file();
    assert_eq!(lock.generation().number, generation.number + 1);
    assert!(!lock.generation().poisoned);
    assert_eq!((lock.committed(), lock.durable(), lock.epoch()), (epoch, epoch, Some((2, false))));
    assert_eq!(lock.durable_at(), maker.journal().tail(), "the epoch commit's record ends at the tail");
    // What the system still had of the stretch is kept, and written: every commit is durable, by where its
    // epoch ended.
    assert_eq!(rows(&mut maker), after);
    for seq in &seqs {
        assert_eq!(maker.durable(*seq), Ok(Durability::Durable), "{seq:?}");
    }
    assert_eq!(maker.durable(Seq::new(1, 9)), Ok(Durability::Lost));
    // The recovering process goes on; the other is expired, whatever it does, and recovering finds nothing.
    assert!(maker.transact(|db| db.put(b"t", b"after", b"it")).is_ok());
    assert_eq!(writer.transact(|db| db.put(b"t", b"x", b"y")).map(|_| ()), Err(Error::Expired));
    assert_eq!(writer.read().map(|_| ()), Err(Error::Expired));
    assert_eq!(writer.recover(), Err(Error::Expired));
    // Attached again, it reads and writes.
    drop(writer);
    let mut again = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    assert!(again.transact(|db| db.put(b"t", b"again", b"too")).is_ok());
    // And after a loss of power, everything recovery wrote out is there.
    maker.sync().expect("it syncs");
    let rows_now = rows(&mut maker);
    drop((maker, again));
    machine.restart(0);
    let mut opened = Hold::open(machine.process(), WHICH, LEAST).expect("it is recovered");
    assert_eq!(rows(&mut opened), rows_now);
}

#[test]
fn an_opener_that_finds_the_flag_recovers_with_the_others_attached() {
    let (machine, _maker, mut writer, _, after) = failed();
    let mut opener = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
    assert_eq!(opener.lock_file().committed(), Seq::new(2, 1));
    assert_eq!(rows(&mut opener), after);
    assert_eq!(writer.transact(|db| db.put(b"t", b"x", b"y")).map(|_| ()), Err(Error::Expired));
}

/// A checkpoint whose record was appended and whose sync of the journal failed is not one the session stands on:
/// recovery takes the one it does, though the newer record is there to be read.
#[test]
fn a_recovery_takes_no_checkpoint_newer_than_the_session_stands_on() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    hold.transact(|db| db.put(b"t", b"a", &[1; 300])).expect("it is committed");
    let stands_on = hold.checkpoint().expect("it is taken").expect("there is something newer");
    hold.transact(|db| db.put(b"t", b"b", &[2; 300])).expect("it is committed");
    // Synced, so that the checkpoint's own sync of the journal is the next, and the one that fails.
    hold.sync().expect("it syncs");
    let after = rows(&mut hold);
    machine.sync_as(Syncing::AsLinux);
    machine.refuse_next_sync(Name::Segment(0));
    assert_eq!(hold.checkpoint(), Err(Error::Poisoned));
    machine.sync_as(Syncing::Refused);
    assert_eq!(hold.lock_file().checkpoints().0, stands_on);
    hold.recover().expect("it recovers");
    assert_eq!(hold.lock_file().checkpoints().0, stands_on);
    assert_eq!(rows(&mut hold), after);
}

/// A process recovering dies at its call numbered `call`; then another process recovers. Say whether it died,
/// the generation before, and the state the second came to.
fn dies_recovering_at(call: u64) -> (Ended, u64, Hold<Process>, Vec<Seq>, Rows) {
    let (machine, maker, writer, seqs, after) = failed();
    let generation = maker.lock_file().generation().number;
    drop((maker, writer));
    let part: Part = Box::new(|process: &mut Process| {
        let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
        let _ = hold.recover();
    });
    let outcome = schedule::run(&machine, 1, Deaths::At { nth: 0, call }, vec![part]);
    assert_eq!(outcome.finding, None);
    let ended = *outcome.ended.values().next().expect("it ran");
    for (lock, process) in machine.held_by_the_dead() {
        machine.let_go(lock, process);
    }
    let mut next = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    // A recovery that died before its last store left the flag set, and this one finishes it; one that died
    // after it had ended.
    if next.lock_file().generation().poisoned {
        assert_ne!(ended, Ended::Finished, "call {call}");
        next.recover().unwrap_or_else(|failed| panic!("call {call}: {failed:?}"));
    }
    assert_eq!(rows(&mut next), after, "call {call}");
    (ended, generation, next, seqs, after)
}

#[test]
fn a_recovery_that_dies_at_any_step_leaves_the_flag_set_and_the_next_finishes_it() {
    let (mut died, mut finished) = (0, 0);
    for call in 0.. {
        let (ended, generation, mut next, seqs, _) = dies_recovering_at(call);
        let lock = next.lock_file();
        assert!(!lock.generation().poisoned, "call {call}");
        // Raised once by each recovery that ended: the dead one's never was.
        assert_eq!(lock.generation().number, generation + 1, "call {call}");
        for seq in &seqs {
            assert_eq!(next.durable(*seq), Ok(Durability::Durable), "call {call}: {seq:?}");
        }
        match ended {
            Ended::Finished => finished += 1,
            _ => died += 1,
        }
        if ended == Ended::Finished {
            break;
        }
    }
    assert!(died > 0 && finished == 1, "{died} died, {finished} finished");
}

/// The commits after one seen are a read of the session's: they are not given while it is to be recovered, nor to a
/// process a recovery expired, and neither is what was read of the journal as that came about.
#[test]
fn the_commits_after_one_seen_are_refused_as_a_read_is() {
    let (_machine, mut maker, mut writer, seqs, _) = failed();
    assert_eq!(maker.changes(seqs[0]), Err(Error::Poisoned));
    maker.recover().expect("it recovers");
    assert!(maker.changes(seqs[0]).is_ok());
    assert_eq!(writer.changes(seqs[0]), Err(Error::Expired));
}
