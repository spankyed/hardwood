//! A sync and the durable number over the simulated machine: what is published durable is on the medium after a
//! loss of power, whoever synced it; a process vouches only for what it had the journal open for, and appends
//! again what it cannot vouch for; and a sync that fails poisons the session.

use hardwood_format::journal::Kind;
use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Error, Hold};
use hardwood_kernel::journal::{Journal, LEAST};
use hardwood_kernel::system::{File, System};
use hardwood_sim::Syncing;
use hardwood_sim::machine::{Machine, Name, Process};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;

/// The commits whose records a process that starts after a loss of power reads in the journal.
fn after_a_loss_of_power(machine: &Machine, seed: u64) -> Vec<Seq> {
    machine.restart(seed);
    let mut process = machine.process();
    let mut journal = Journal::open(&mut process, WHICH, LEAST).expect("it is there");
    let mut reading = journal.read();
    let mut found = Vec::new();
    while let Some((_, record)) = reading.next(&mut process).expect("the system answers") {
        if let Kind::Commit { seq, .. } = record.kind {
            found.push(seq);
        }
    }
    found
}

/// A machine with a database made and `commits` commits by a second process, none of them synced.
fn made(commits: u32) -> (Machine, Hold<Process>, Hold<Process>) {
    let machine = Machine::new();
    let maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let mut writer = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    for n in 0..commits {
        writer.transact(|db| db.put(b"t", format!("k{n}").as_bytes(), &[n as u8; 400])).expect("it is committed");
    }
    (machine, maker, writer)
}

#[test]
fn what_a_process_syncs_of_its_own_is_on_the_medium() {
    for seed in 0..12 {
        // The process that made the database, its epoch commit, and three commits of its own.
        let machine = Machine::new();
        let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        for n in 0..3u8 {
            writer.transact(|db| db.put(b"t", &[n], &[n; 400])).expect("it is committed");
        }
        assert_eq!(writer.lock_file().durable(), Seq::NONE);
        assert_eq!(writer.sync(), Ok(Seq::new(1, 4)));
        let lock = writer.lock_file();
        assert_eq!((lock.durable(), lock.durable_at()), (Seq::new(1, 4), lock.words(lock.state().in_use).tail));
        // Nothing more to sync: it says so and does nothing. And what it vouched for it did not append again.
        assert_eq!(writer.sync(), Ok(Seq::new(1, 4)));
        assert_eq!(writer.journal().appended_again(), 0);
        // A process that joined after the maker's epoch commit was written, and nobody synced it, could not vouch
        // for it: that is the case appending again is for.
        let found = after_a_loss_of_power(&machine, seed);
        assert!(
            found.starts_with(&[Seq::new(1, 1), Seq::new(1, 2), Seq::new(1, 3), Seq::new(1, 4)]),
            "seed {seed}: {found:?}"
        );
    }
}

#[test]
fn a_process_that_had_the_journal_open_before_another_s_commits_makes_them_durable() {
    for seed in 0..12 {
        // The maker had the journal open before the writer's commits were appended.
        let (machine, mut maker, _writer) = made(3);
        assert_eq!(maker.sync(), Ok(Seq::new(1, 4)));
        assert_eq!(maker.journal().appended_again(), 0, "it vouches for them, and appends nothing again");
        let found = after_a_loss_of_power(&machine, seed);
        assert!(
            found.starts_with(&[Seq::new(1, 1), Seq::new(1, 2), Seq::new(1, 3), Seq::new(1, 4)]),
            "seed {seed}: {found:?}"
        );
    }
}

/// A process appends, a sync of it fails and is told to that process alone, which is gone before it says so;
/// another opens the journal after, and its sync would be told nothing. So it appends again what it cannot vouch
/// for, and what it publishes durable is on the medium.
#[test]
fn a_stretch_whose_failed_write_back_was_told_to_nobody_living_is_appended_again_and_made_durable() {
    for seed in 0..12 {
        let (machine, _maker, _writer) = made(2);
        // The writer's own sync of it fails, as Linux fails it: some of what was dirty is written and the rest
        // marked clean without being written. The writer is gone before it can poison anything.
        machine.sync_as(Syncing::AsLinux);
        let mut gone = machine.process();
        let mut segment = gone.segment(0, false).expect("the system answers").expect("it is there");
        machine.refuse_next_sync(Name::Segment(0));
        assert!(segment.sync().is_err());
        // What the system gave up on is still in its cache, and not on the medium.
        let late = Hold::join(machine.process(), WHICH, LEAST, 1);
        let mut late = late.expect("it is laid out");
        assert_eq!(late.sync(), Ok(Seq::new(1, 3)));
        assert_eq!(late.journal().appended_again(), 1);
        // Having appended them again, it vouches for them: a commit after is synced without appending again.
        late.transact(|db| db.put(b"t", b"after", b"it")).expect("it is committed");
        assert_eq!(late.sync(), Ok(Seq::new(1, 4)));
        assert_eq!(late.journal().appended_again(), 1);
        let found = after_a_loss_of_power(&machine, seed);
        assert!(found.starts_with(&[Seq::new(1, 1), Seq::new(1, 2), Seq::new(1, 3)]), "seed {seed}: {found:?}");
    }
}

/// An epoch record is on the medium only with every record before it: one begun by a process that cannot vouch
/// for the stretch before it appends that stretch again first, and after a loss of power every commit before the
/// record is there.
#[test]
fn an_epoch_begun_by_a_process_that_cannot_vouch_for_what_is_before_it_keeps_all_of_it() {
    for seed in 0..12 {
        // Enough commits that what the system gives up on is pages the epoch record does not lie in.
        let (machine, _maker, _writer) = made(12);
        machine.sync_as(Syncing::AsLinux);
        let mut gone = machine.process();
        let mut segment = gone.segment(0, false).expect("the system answers").expect("it is there");
        machine.refuse_next_sync(Name::Segment(0));
        assert!(segment.sync().is_err());
        let mut late = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
        late.begin_epoch(2, Some((1, 13))).expect("it begins");
        assert_eq!(late.journal().appended_again(), 1);
        let found = after_a_loss_of_power(&machine, seed);
        let before: Vec<Seq> = (1..=13).map(|place| Seq::new(1, place)).collect();
        assert!(found.starts_with(&before), "seed {seed}: {found:?}");
    }
}

/// A sync that fails is told to the process that wrote, which poisons the session: nothing more is committed or
/// synced, and the durable number does not move.
#[test]
fn a_sync_that_fails_poisons_the_session() {
    let (machine, _maker, mut writer) = made(2);
    machine.refuse_next_sync(Name::Segment(0));
    assert_eq!(writer.sync(), Err(Error::Poisoned));
    assert!(writer.lock_file().generation().poisoned);
    assert_eq!(writer.lock_file().durable(), Seq::NONE);
    assert_eq!(writer.sync(), Err(Error::Poisoned));
    assert_eq!(writer.transact(|db| db.put(b"t", b"x", b"y")).map(|(seq, _)| seq), Err(Error::Poisoned));
}

/// A process told of a failed write-back by the system while appending again what it could not vouch for, as a
/// sync of what it wrote fails, poisons the session too.
#[test]
fn a_late_opener_s_sync_of_what_it_appended_again_is_told_of_its_failure() {
    let (machine, _maker, _writer) = made(2);
    machine.sync_as(Syncing::AsLinux);
    let mut late = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    machine.refuse_next_sync(Name::Segment(0));
    assert_eq!(late.sync(), Err(Error::Poisoned));
    assert_eq!(late.lock_file().durable(), Seq::NONE);
}

/// A process that joins when every commit is durable vouches for what it writes after: it appends nothing again, of
/// the segment it found or of one another process made since, which it opens once that one's commits are durable.
#[test]
fn a_process_vouches_for_what_it_writes_after_all_before_it_is_durable() {
    let machine = Machine::new();
    let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    maker.transact(|db| db.put(b"t", b"a", b"1")).expect("it is committed");
    maker.sync().expect("it syncs");
    let mut joined = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    let own = joined.transact(|db| db.put(b"t", b"b", b"2")).expect("it is committed").0;
    assert_eq!(joined.sync(), Ok(own));
    assert_eq!(joined.journal().appended_again(), 0, "in the segment it found");
    // The other moves into segments of its own making, and syncs.
    for n in 0..4u8 {
        maker.transact(|db| db.put(b"t", &[n], &[n; 600 << 10])).expect("it is committed");
    }
    let theirs = maker.sync().expect("it syncs");
    let (found, tail) = (joined.journal().tail().segment, maker.journal().tail().segment);
    assert!(tail > found, "in another segment");
    joined.catch_up().expect("it follows");
    let own = joined.transact(|db| db.put(b"t", b"c", b"3")).expect("it is committed").0;
    assert!(own > theirs);
    assert_eq!(joined.sync(), Ok(own));
    assert_eq!(joined.journal().appended_again(), 0, "in one made since");
}
