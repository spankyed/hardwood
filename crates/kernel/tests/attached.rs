//! Recovery with processes attached, over the simulated machine: a sync that fails poisons the session, and while
//! the flag is set nothing is read or committed; one process recovers, appending again what the system may have
//! given up on and beginning a new epoch, synced; the generation moves, and every other process is expired until it
//! attaches again; and a recovery that dies at any step is finished by the next.

use hardwood_format::journal::{Kind, Record, Segment};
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
    let vouched = maker.vouched();
    let epoch = maker.recover().expect("it recovers");
    assert_eq!(epoch, Seq::new(2, 1));
    let lock = maker.lock_file();
    assert_eq!(lock.generation().number, generation.number + 1);
    assert!(!lock.generation().poisoned);
    assert_eq!((lock.committed(), lock.durable(), lock.epoch()), (epoch, epoch, Some((2, false))));
    // The epoch commit's record ends where the durable number's does, and the recovery, letting go, vouches for it
    // in a record of 40 bytes after it (D2c).
    assert_eq!(maker.vouched(), vouched + 1);
    let end = lock.durable_at();
    assert_eq!((end.segment, end.at + 40), (maker.journal().tail().segment, maker.journal().tail().at));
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

/// The newest commit whose record is whole on the medium, every record before it whole too, read of its bytes by the
/// format alone and nothing of the kernel's.
fn on_the_medium(machine: &Machine) -> Seq {
    let bytes = machine.synced(Name::Segment(0)).expect("it is there");
    let (mut at, mut newest) = (Segment::BYTES, Seq::NONE);
    while let Some(head) = bytes.get(at..at + 4) {
        let len = u32::from_le_bytes(head.try_into().expect("four bytes")) as usize;
        let Some(Ok(record)) = bytes.get(at..at + len).filter(|record| !record.is_empty()).map(Record::read) else {
            break;
        };
        if let Kind::Commit { seq, .. } = record.kind {
            newest = seq;
        }
        at += len;
    }
    newest
}

/// What the system gave up on, and has since evicted, is gone: recovery's reading of the journal stops at the
/// first record it no longer has, and every commit from there is lost. The commits before, up to the newest whole
/// on the medium and no fewer, are kept and durable, each answered so once the new epoch's commit is; the lost ones are answered lost, and the rows are those of
/// the last commit kept. Which sectors the failed sync wrote is drawn from a seed for each run, so that across
/// them some commits after the last sync are kept, what the failed sync wrote before it gave up, and some lost.
#[test]
fn what_a_failed_sync_gave_up_on_and_the_system_evicted_is_lost_and_answered_so() {
    let (mut lost, mut kept) = (0, 0);
    for seed in 0..64u64 {
        let commits = 1 + (seed % 9) as u8;
        let machine = Machine::new();
        machine.draw_from(seed);
        let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        let synced = maker.transact(|db| db.put(b"t", b"a", &[1; 300])).expect("it is committed").0;
        maker.sync().expect("it syncs");
        let mut writer = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
        let mut each = vec![(synced, rows(&mut writer))];
        for n in 0..commits {
            let (seq, _) = writer.transact(|db| db.put(b"t", &[b'b' + n], &[n; 300])).expect("it is committed");
            each.push((seq, rows(&mut writer)));
        }
        machine.sync_as(Syncing::AsLinux);
        machine.refuse_next_sync(Name::Segment(0));
        assert_eq!(writer.sync(), Err(Error::Poisoned));
        machine.sync_as(Syncing::Refused);
        // The system lets go of what it gave up on: from now on the medium's bytes are what is read.
        machine.evict(Name::Segment(0));
        let last = on_the_medium(&machine);
        maker.recover().expect("it recovers");
        for (seq, _) in &each {
            let answer = maker.durable(*seq);
            let wanted = if *seq <= last { Durability::Durable } else { Durability::Lost };
            assert_eq!(answer, Ok(wanted), "seed {seed}, {commits} commits: {seq:?}");
        }
        assert!(last >= synced, "seed {seed}, {commits} commits: what was synced is kept");
        let rows_kept = &each.iter().find(|(seq, _)| *seq == last).expect("it is one of them").1;
        assert_eq!(&rows(&mut maker), rows_kept, "seed {seed}, {commits} commits");
        lost += each.iter().filter(|(seq, _)| *seq > last).count();
        kept += each.iter().filter(|(seq, _)| *seq > synced && *seq <= last).count();
    }
    // Across the seeds the failed sync wrote some of what came after the last sync and dropped the rest: both
    // endings are reached.
    eprintln!("evicted: {lost} lost, {kept} kept past the synced commit");
    assert!(lost > 0 && kept > 0, "{lost} lost, {kept} kept past the synced commit");
}

/// While the flag is set no number is answered, of the epoch the process knows or one before, and nothing is synced:
/// a process that asks or syncs is told the session failed, without the writer lock as with it.
#[test]
fn while_a_sync_has_failed_nothing_is_answered_or_synced() {
    let (_machine, mut maker, mut writer, seqs, _) = failed();
    for hold in [&mut maker, &mut writer] {
        assert_eq!(hold.durable(seqs[0]), Err(Error::Poisoned));
        assert_eq!(hold.durable(seqs[3]), Err(Error::Poisoned));
        assert_eq!(hold.sync(), Err(Error::Poisoned));
    }
}

/// A process a recovery expired is answered nothing and syncs nothing, though it asks of the new epoch and its
/// descriptors were open before the commit it would sync: what it vouches for is of the session before.
#[test]
fn a_process_a_recovery_expired_neither_answers_nor_syncs() {
    let (_machine, mut maker, mut writer, _, _) = failed();
    let epoch = maker.recover().expect("it recovers");
    let next = maker.transact(|db| db.put(b"t", b"after", b"it")).expect("it is committed").0;
    assert_eq!(writer.durable(epoch), Err(Error::Expired));
    assert_eq!(writer.durable(next), Err(Error::Expired));
    assert_eq!(writer.sync(), Err(Error::Expired));
    assert_eq!(maker.lock_file().durable(), epoch, "nothing was made durable by the expired process");
    assert_eq!(maker.durable(next), Ok(Durability::NotYet));
}

/// Under its own write held open, a process answers a number of an epoch before the session's by where that epoch
/// ended, without asking for the writer lock it holds.
#[test]
fn under_a_write_held_open_a_number_of_an_earlier_epoch_is_answered_by_its_end() {
    let (_machine, mut maker, _writer, seqs, _) = failed();
    maker.recover().expect("it recovers");
    maker.begin().expect("a write is held open");
    maker.tree().put(b"t", b"held", b"open").expect("it is put");
    for seq in &seqs {
        assert_eq!(maker.durable(*seq), Ok(Durability::Durable), "{seq:?}");
    }
    assert_eq!(maker.durable(Seq::new(1, 9)), Ok(Durability::Lost));
    maker.give_up().expect("it is given up");
}
