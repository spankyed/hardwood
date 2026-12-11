//! A session's epoch and whether a number is durable: a new database begins its first epoch with an epoch record
//! and an epoch commit; a number of the session's epoch is durable once the durable number reaches it; and a
//! number of an earlier epoch is answered by where its epoch ended, believed once the epoch commit that says so
//! is durable, and lost if a believed epoch commit of a later epoch says nothing of its epoch.

use hardwood_format::journal::{Kind, Op};
use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Durability, Hold};
use hardwood_kernel::journal::{Journal, LEAST};
use hardwood_kernel::tree::{At, Db, Done, EPOCHS};
use hardwood_sim::Sim;
use hardwood_sim::machine::{Machine, Process};
use hardwood_sim::schedule::{self, Deaths, Ended, Part};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;

/// Records, each as its kind and its operations.
type Records = Vec<(Kind, Vec<String>)>;

/// Every record the journal holds, as its kind and operations, read from its files.
fn records(machine: &Machine) -> Records {
    let mut process = machine.process();
    let mut journal = Journal::open(&mut process, WHICH, LEAST).expect("it is there");
    let mut reading = journal.read();
    let mut all = Vec::new();
    while let Some((_, record)) = reading.next(&mut process).expect("the system answers") {
        all.push((record.kind, record.ops().map(|op| format!("{op:?}")).collect()));
    }
    all
}

/// The operations of the first epoch commit there is: the epochs tree made, by the end put into it, and the end.
fn first_end(epoch: u32, place: u32) -> Vec<String> {
    let made = Op::Create { tree: EPOCHS, layout: Default::default() };
    vec![format!("{made:?}"), format!("{:?}", Op::Ended { epoch, place })]
}

fn made() -> (Machine, Hold<Process>) {
    let machine = Machine::new();
    let hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    (machine, hold)
}

#[test]
fn a_new_database_begins_its_first_epoch_with_its_record_and_its_commit() {
    let (machine, mut hold) = made();
    assert_eq!(hold.lock_file().epoch(), Some((1, false)));
    assert_eq!(hold.lock_file().committed(), Seq::new(1, 1));
    assert_eq!(hold.tree().ends(At::Newest), Ok(Vec::new()));
    let all = records(&machine);
    assert_eq!(all.len(), 2, "{all:?}");
    assert!(matches!(all[0].0, Kind::Epoch { .. }));
    assert!(matches!(all[1].0, Kind::Commit { seq, .. } if seq == Seq::new(1, 1)), "{all:?}");
    assert!(all[1].1.is_empty(), "the first epoch ends none before it");
    // The epoch record is on the medium before anything is committed in the epoch.
    machine.restart(1);
    assert!(matches!(records(&machine).first().map(|record| record.0), Some(Kind::Epoch { .. })));
}

#[test]
fn a_number_of_the_session_s_epoch_is_durable_once_the_durable_number_reaches_it() {
    let (_machine, mut hold) = made();
    let (seq, _) = hold.transact(|db| db.put(b"t", b"k", b"v")).expect("it is committed");
    assert_eq!(seq, Seq::new(1, 2));
    assert_eq!(hold.durable(seq), Ok(Durability::NotYet));
    assert_eq!(hold.sync(), Ok(seq));
    assert_eq!(hold.durable(seq), Ok(Durability::Durable));
    assert_eq!(hold.durable(Seq::new(1, 1)), Ok(Durability::Durable));
    // A number not yet made is not yet durable, whatever it is compared with.
    assert_eq!(hold.durable(Seq::new(1, 3)), Ok(Durability::NotYet));
}

/// Epoch 1 kept commits up to its second place, and lost the third: the epoch commit of epoch 2 says so. Until
/// that commit is durable nothing of epoch 1 is answered by it; once it is, the second is durable and the third is
/// lost, whatever the durable number of epoch 2 is.
#[test]
fn a_number_of_an_earlier_epoch_is_answered_by_where_its_epoch_ended_once_that_is_durable() {
    let (machine, mut hold) = made();
    hold.transact(|db| db.put(b"t", b"kept", b"v")).expect("it is committed");
    hold.transact(|db| db.put(b"t", b"lost", b"v")).expect("it is committed");
    let seq = hold.begin_epoch(2, Some((1, 2))).expect("it begins");
    assert_eq!((seq, hold.lock_file().epoch()), (Seq::new(2, 1), Some((2, false))));
    for (held, before) in [(Seq::new(1, 2), Durability::NotYet), (Seq::new(1, 3), Durability::NotYet)] {
        assert_eq!(hold.durable(held), Ok(before), "{held:?}: the epoch commit is not durable yet");
    }
    assert_eq!(hold.sync(), Ok(Seq::new(2, 1)));
    assert_eq!(hold.durable(Seq::new(1, 1)), Ok(Durability::Durable));
    assert_eq!(hold.durable(Seq::new(1, 2)), Ok(Durability::Durable));
    assert_eq!(hold.durable(Seq::new(1, 3)), Ok(Durability::Lost));
    assert_eq!(hold.durable(Seq::new(1, 9)), Ok(Durability::Lost));
    assert_eq!(hold.durable(Seq::new(2, 1)), Ok(Durability::Durable));
    assert_eq!(hold.durable(Seq::new(2, 2)), Ok(Durability::NotYet));
    assert_eq!(hold.tree().ends(At::Newest), Ok(vec![(1, 2, 2)]));
    // The epoch commit carries the end as an operation, and its epoch record is before it.
    let all = records(&machine);
    let at = all.iter().position(|(kind, _)| matches!(kind, Kind::Commit { seq, .. } if *seq == Seq::new(2, 1)));
    let at = at.expect("the epoch commit is there");
    assert!(matches!(all[at - 1].0, Kind::Epoch { .. }));
    assert_eq!(all[at].1, first_end(1, 2));
}

/// Epoch 2 began and its epoch commit was never part of the history; epoch 3's says where epoch 1 ended. So a
/// number of epoch 2 is lost, once that commit is durable, and nothing will say otherwise.
#[test]
fn a_number_of_an_epoch_that_never_reached_the_history_is_lost_once_a_later_epoch_commit_is_durable() {
    let (_machine, mut hold) = made();
    hold.transact(|db| db.put(b"t", b"k", b"v")).expect("it is committed");
    let three = hold.begin_epoch(3, Some((1, 2))).expect("it begins");
    assert_eq!(three, Seq::new(3, 1));
    assert_eq!(hold.durable(Seq::new(2, 1)), Ok(Durability::NotYet));
    assert_eq!(hold.sync(), Ok(three));
    assert_eq!(hold.durable(Seq::new(2, 1)), Ok(Durability::Lost));
    assert_eq!(hold.durable(Seq::new(1, 2)), Ok(Durability::Durable));
}

/// An epoch commit done again from its record says the same end: replay puts it into the epochs tree.
#[test]
fn an_epoch_s_end_is_done_again_from_its_record() {
    let mut db = Db::create(Sim::new(), PAGE, WHICH).expect("an empty file takes a database");
    db.begin_as(Seq::new(4, 1)).expect("no write is open");
    db.apply(&Op::Ended { epoch: 3, place: 77 }).expect("it is done again");
    let made = Done::Create { tree: EPOCHS.to_vec(), layout: Default::default() };
    assert_eq!(db.done(), Ok(&[made, Done::Ended { epoch: 3, place: 77 }][..]));
    assert_eq!(Done::of(&Op::Ended { epoch: 3, place: 77 }), Some(Done::Ended { epoch: 3, place: 77 }));
    db.commit().expect("it is committed");
    assert_eq!(db.ends(At::Newest), Ok(vec![(3, 77, 4)]));
    assert_eq!(db.get(At::Newest, EPOCHS, &3u32.to_be_bytes()), Ok(Some([0, 0, 0, 77, 0, 0, 0, 4].to_vec())));
}

/// An epoch that reached the history and whose end is not believed yet is not yet answered: the epoch commit of
/// its own epoch, which ended the one before, says nothing against it.
#[test]
fn a_number_of_an_epoch_whose_end_is_not_believed_yet_is_not_yet_answered() {
    let (_machine, mut hold) = made();
    hold.begin_epoch(2, Some((1, 1))).expect("it begins");
    let (two, _) = hold.transact(|db| db.put(b"t", b"k", b"v")).expect("it is committed");
    assert_eq!(hold.sync(), Ok(two));
    hold.begin_epoch(3, Some((2, 2))).expect("it begins");
    // Epoch 3's commit is not durable: only epoch 2's, which ended epoch 1, is believed.
    assert_eq!(hold.durable(two), Ok(Durability::NotYet));
    assert_eq!(hold.sync(), Ok(Seq::new(3, 1)));
    assert_eq!(hold.durable(two), Ok(Durability::Durable));
}

/// A database with commit 2 made, and a process beginning epoch 2 dying at its call numbered `call`. Say whether it
/// died, the journal's records right after, and what the next writer's first commit is, with the journal's records
/// once it is made.
fn dies_beginning_at(call: u64) -> (Ended, Records, Seq, Records) {
    let (machine, mut maker) = made();
    maker.transact(|db| db.put(b"t", b"before", b"it")).expect("it is committed");
    let part: Part = Box::new(|process: &mut Process| {
        let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
        let _ = hold.begin_epoch(2, Some((1, 2)));
    });
    let outcome = schedule::run(&machine, 1, Deaths::At { nth: 0, call }, vec![part]);
    assert_eq!(outcome.finding, None);
    let ended = *outcome.ended.values().next().expect("it ran");
    for (lock, process) in machine.held_by_the_dead() {
        machine.let_go(lock, process);
    }
    let after_death = records(&machine);
    let mut next = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    let (seq, _) = next.transact(|db| db.put(b"t", b"after", b"too")).expect("it is committed");
    assert!(!next.lock_file().state().in_progress, "call {call}");
    (ended, after_death, seq, records(&machine))
}

fn commit_of(kind: &Kind) -> Option<Seq> {
    match kind {
        Kind::Commit { seq, .. } => Some(*seq),
        _ => None,
    }
}

/// A writer that dies beginning an epoch leaves it begun whole, its epoch commit the epoch's first, after its record,
/// and saying where the epoch before ended; or not begun at all, an epoch record nothing was switched past being
/// written over as any record at the tail is. Either way the next writer's commit follows the record before it.
#[test]
fn a_writer_that_dies_beginning_an_epoch_leaves_it_begun_whole_or_not_at_all() {
    let (mut begun, mut not, mut recorded_only) = (0, 0, 0);
    for call in 0.. {
        let (ended, after_death, seq, all) = dies_beginning_at(call);
        // The next writer's commit follows the record before it: the journal is read through it.
        assert!(
            all.iter().any(|(kind, _)| commit_of(kind) == Some(seq)),
            "call {call}: the next commit {seq:?} is not read: {all:?}"
        );
        let commits: Vec<Seq> = all.iter().filter_map(|(kind, _)| commit_of(kind)).collect();
        if seq == Seq::new(1, 3) {
            // Not begun: the epoch is never 2's.
            assert!(commits.iter().all(|seq| seq.epoch() == 1), "call {call}: {all:?}");
            not += 1;
        } else {
            assert_eq!(seq, Seq::new(2, 2), "call {call}");
            let first = all.iter().position(|(kind, _)| commit_of(kind) == Some(Seq::new(2, 1)));
            let first = first.unwrap_or_else(|| panic!("call {call}: no epoch commit: {all:?}"));
            assert_eq!(all[first].1, first_end(1, 2), "call {call}");
            assert!(matches!(all[first - 1].0, Kind::Epoch { .. }), "call {call}: {all:?}");
            if after_death.iter().any(|(kind, _)| commit_of(kind) == Some(Seq::new(2, 1))) {
                begun += 1;
            } else {
                recorded_only += 1;
            }
        }
        if ended == Ended::Finished {
            break;
        }
    }
    // Deaths before the epoch record, between it and the epoch commit, and after: each is reached.
    assert!(not > 0 && recorded_only > 0 && begun > 0, "{not} not begun, {recorded_only} recorded only, {begun} begun");
}

/// What a write is to commit as is asked inside it, and is what it commits as: at an epoch's last place, and at the
/// first write after, which commits after the next epoch's own commit, where the one after the newest commit asked
/// before the write is no number at all. A write held open across calls says the same.
#[test]
fn a_write_asked_what_it_commits_as_says_so_at_an_epoch_s_end() {
    let (_machine, mut hold) = made();
    hold.transact(|db| db.put(b"t", b"a", b"1")).expect("it is committed");
    let lock = hold.lock_file();
    let in_use = lock.state().in_use;
    let mut words = lock.words(in_use);
    words.committed = Seq::new(1, u32::MAX - 1);
    lock.write_words(in_use, &words);
    lock.store_committed(words.committed);
    // Each says it maintains, so is made: a write that does nothing commits nothing.
    let asked = |db: &mut Db<_>| {
        db.maintains()?;
        db.seq(At::Writing)
    };
    let (committed, last) = hold.transact(asked).expect("it is committed");
    assert_eq!((committed, last), (Seq::new(1, u32::MAX), Seq::new(1, u32::MAX)));
    assert_eq!(hold.lock_file().committed().next(), None, "a number worked out before the write");
    let (committed, next) = hold.transact(asked).expect("it is committed");
    assert_eq!((committed, next), (Seq::new(2, 2), Seq::new(2, 2)));
    let begun = hold.begin().expect("a write is held open");
    assert_eq!(hold.tree().seq(At::Writing), Ok(begun));
    hold.tree().maintains().expect("a write is open");
    assert_eq!(hold.commit(), Ok(begun));
    assert_eq!(begun, Seq::new(2, 3));
}

/// A session whose epoch has no place left begins the next epoch where it stands, as any epoch begins: its record,
/// synced, and its epoch commit, which says the epoch before ended at its last place. A recovery after replays
/// both, and a number of the full epoch is answered by where it ended.
#[test]
fn a_session_whose_epoch_has_no_place_left_begins_the_next_where_it_stands() {
    let (machine, mut hold) = made();
    hold.transact(|db| db.put(b"t", b"a", b"1")).expect("it is committed");
    // The session has made as many commits as a place holds, but one: the copy in use and the number say so, and
    // the tree follows them, as it follows another process's commit.
    let lock = hold.lock_file();
    let in_use = lock.state().in_use;
    let mut words = lock.words(in_use);
    words.committed = Seq::new(1, u32::MAX - 1);
    lock.write_words(in_use, &words);
    lock.store_committed(words.committed);
    let (last, _) = hold.transact(|db| db.put(b"t", b"b", b"2")).expect("it is committed");
    assert_eq!(last, Seq::new(1, u32::MAX));
    let (next, _) = hold.transact(|db| db.put(b"t", b"c", b"3")).expect("it is committed");
    assert_eq!(next, Seq::new(2, 2));
    assert_eq!(hold.lock_file().epoch(), Some((2, false)));
    assert_eq!(hold.tree().ends(At::Newest), Ok(vec![(1, u32::MAX, 2)]));
    assert_eq!(hold.sync(), Ok(next));
    assert_eq!(hold.durable(last), Ok(Durability::Durable));
    assert_eq!(hold.durable(Seq::new(2, 3)), Ok(Durability::NotYet));
    let all = records(&machine);
    let at = all.iter().position(|(kind, _)| matches!(kind, Kind::Commit { seq, .. } if *seq == Seq::new(2, 1)));
    let at = at.expect("the epoch commit is there");
    assert!(matches!(all[at - 1].0, Kind::Epoch { .. }));
    // The epochs' tree is made by the first epoch that ends, and is recorded as made.
    let made = Op::Create { tree: b"\0epochs", layout: Default::default() };
    let ended = Op::Ended { epoch: 1, place: u32::MAX };
    assert_eq!(all[at].1, [made, ended].map(|op| format!("{op:?}")));
    let rows = hold.tree().scan(At::Newest, b"t", &(std::ops::Bound::Unbounded, std::ops::Bound::Unbounded), false, 9);
    drop(hold);
    machine.restart(0);
    let mut opened = Hold::open(machine.process(), WHICH, LEAST).expect("it is recovered");
    assert_eq!(opened.lock_file().committed(), next);
    let again =
        opened.tree().scan(At::Newest, b"t", &(std::ops::Bound::Unbounded, std::ops::Bound::Unbounded), false, 9);
    assert_eq!(again, rows);
    assert_eq!(opened.lock_file().pending_epoch(), Some(3));
}

/// A process that joined while the session's epoch had places left, and writes after another took the last, begins
/// the next epoch itself: its write is the next epoch's second commit, and a recovery after comes to the same.
#[test]
fn a_process_that_joined_before_the_last_place_begins_the_next_epoch_when_it_writes() {
    let (machine, mut first) = made();
    first.transact(|db| db.put(b"t", b"a", b"1")).expect("it is committed");
    let mut second = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    let lock = first.lock_file();
    let in_use = lock.state().in_use;
    let mut words = lock.words(in_use);
    words.committed = Seq::new(1, u32::MAX - 1);
    lock.write_words(in_use, &words);
    lock.store_committed(words.committed);
    let (last, _) = first.transact(|db| db.put(b"t", b"b", b"2")).expect("it is committed");
    assert_eq!(last, Seq::new(1, u32::MAX));
    let (next, _) = second.transact(|db| db.put(b"t", b"c", b"3")).expect("it is committed");
    assert_eq!(next, Seq::new(2, 2));
    assert_eq!(second.tree().ends(At::Newest), Ok(vec![(1, u32::MAX, 2)]));
    // The first, still in epoch 1 as it knows it, follows into epoch 2.
    let (after, _) = first.transact(|db| db.put(b"t", b"d", b"4")).expect("it is committed");
    assert_eq!(after, Seq::new(2, 3));
    let all = (std::ops::Bound::Unbounded, std::ops::Bound::Unbounded);
    let rows = first.tree().scan(At::Newest, b"t", &all, false, 9);
    assert_eq!(first.sync(), Ok(after));
    drop((first, second));
    machine.restart(0);
    let mut opened = Hold::open(machine.process(), WHICH, LEAST).expect("it is recovered");
    assert_eq!(opened.lock_file().committed(), after);
    assert_eq!(opened.tree().scan(At::Newest, b"t", &all, false, 9), rows);
    assert_eq!(opened.tree().ends(At::Newest), Ok(vec![(1, u32::MAX, 2)]));
}

/// A database with two commits made and synced, the machine restarted, and a recovery that found nobody there: the
/// session's epoch, 2, is left to its first write. Say the newest commit the recovery kept. The sync finds a write of
/// another process's holding the lock and leaves the record that vouches to it, and both end before it is appended
/// (D2c): so no record carries the newest commit durable, and the recovery publishes what the newest commit's carries.
fn recovered() -> (Machine, Hold<Process>, Seq) {
    let (machine, mut hold) = made();
    hold.transact(|db| db.put(b"t", b"a", b"1")).expect("it is committed");
    let (newest, _) = hold.transact(|db| db.put(b"t", b"b", b"2")).expect("it is committed");
    let mut writing = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
    writing.begin().expect("a write is open");
    assert_eq!(hold.sync(), Ok(newest));
    assert_eq!(hold.vouched(), 0, "left to the write");
    drop((hold, writing));
    machine.restart(0);
    let opened = Hold::open(machine.process(), WHICH, LEAST).expect("it is recovered");
    assert_eq!((opened.lock_file().committed(), opened.lock_file().pending_epoch()), (newest, Some(2)));
    (machine, opened, newest)
}

/// After a recovery that found nobody there, the newest commit it kept is of the epoch before the session's, and only
/// the session's epoch commit says where that epoch ended. A sync before any write begins the epoch, its record and
/// its commit, as the first write would: the number is answered with nothing written after it.
#[test]
fn a_sync_after_a_recovery_begins_the_session_s_epoch_and_answers_what_it_kept() {
    let (machine, mut opened, newest) = recovered();
    assert_eq!(opened.durable(newest), Ok(Durability::NotYet), "nothing says where epoch 1 ended");
    let before = records(&machine).len();
    assert_eq!(opened.sync(), Ok(Seq::new(2, 1)));
    let lock = opened.lock_file();
    assert_eq!((lock.pending_epoch(), lock.epoch(), lock.committed()), (None, Some((2, false)), Seq::new(2, 1)));
    assert_eq!(opened.durable(newest), Ok(Durability::Durable));
    assert_eq!(opened.durable(newest.next().expect("a place")), Ok(Durability::Lost));
    // And the sync, leaving its commit durable, vouches for it (D2c).
    let all = records(&machine);
    assert_eq!(all.len(), before + 3, "{all:?}");
    assert!(matches!(all[before].0, Kind::Epoch { .. }), "{all:?}");
    assert!(matches!(all[before + 1].0, Kind::Commit { seq, .. } if seq == Seq::new(2, 1)), "{all:?}");
    assert_eq!(all[before + 1].1, first_end(1, newest.place()));
    assert!(matches!(all[before + 2].0, Kind::Vouch), "{all:?}");
    assert_eq!(opened.vouched(), 1);
    let (next, _) = opened.transact(|db| db.put(b"t", b"c", b"3")).expect("it is committed");
    assert_eq!(next, Seq::new(2, 2), "the epoch is begun once");
}

/// A process that joined the session before anything was written begins the epoch at its sync too, for the session:
/// the one that recovered is answered by it, and a sync after begins nothing again.
#[test]
fn a_sync_by_a_process_that_joined_before_any_write_begins_the_epoch_for_the_session() {
    let (machine, mut opened, newest) = recovered();
    let mut joined = Hold::open(machine.process(), WHICH, LEAST).expect("it joins");
    assert_eq!(joined.durable(newest), Ok(Durability::NotYet));
    assert_eq!(joined.sync(), Ok(Seq::new(2, 1)));
    assert_eq!(opened.durable(newest), Ok(Durability::Durable));
    assert_eq!(joined.durable(newest), Ok(Durability::Durable));
    assert_eq!(opened.sync(), Ok(Seq::new(2, 1)));
    let (next, _) = opened.transact(|db| db.put(b"t", b"c", b"3")).expect("it is committed");
    assert_eq!(next, Seq::new(2, 2));
}

/// A session that only reads appends nothing: a process that reads, asks without a sync, and closes leaves the journal
/// as the recovery left it, though its close syncs what was not durable, and the epoch to the next write or sync.
#[test]
fn a_session_that_only_reads_and_asks_appends_nothing() {
    let (machine, mut opened, newest) = recovered();
    let before = records(&machine).len();
    assert_eq!(opened.tree().get(At::Newest, b"t", b"b"), Ok(Some(b"2".to_vec())));
    assert_eq!(opened.durable(newest), Ok(Durability::NotYet));
    assert!(opened.lock_file().durable() < newest, "the close has something to sync");
    opened.close(false);
    assert_eq!(opened.lock_file().durable(), newest, "the close synced it");
    assert_eq!(records(&machine).len(), before);
    assert_eq!(opened.lock_file().pending_epoch(), Some(2));
}

/// A loss of power right after a database is made can take its first commit, which the epoch record is synced
/// before and the commit is not: the history is lost whole, and the next epoch's commit says where no epoch ended. A
/// number of the first epoch a caller kept is lost, and is answered so once that commit is durable, and not before.
#[test]
fn a_number_of_a_history_lost_whole_is_lost_once_the_next_epoch_s_commit_is_durable() {
    let mut lost_whole = 0;
    for seed in 0..32 {
        let (machine, hold) = made();
        let first = hold.lock_file().committed();
        assert_eq!(first, Seq::new(1, 1));
        drop(hold);
        machine.restart(seed);
        let mut opened = Hold::open(machine.process(), WHICH, LEAST).expect("it is recovered");
        if opened.lock_file().committed() != Seq::NONE {
            continue;
        }
        lost_whole += 1;
        assert_eq!(opened.durable(first), Ok(Durability::NotYet), "seed {seed}: epoch 2 is not begun");
        let (written, _) = opened.transact(|db| db.put(b"t", b"k", b"v")).expect("it is committed");
        assert_eq!(written, Seq::new(2, 2), "seed {seed}");
        assert_eq!(opened.durable(first), Ok(Durability::NotYet), "seed {seed}: epoch 2's commit is not durable");
        assert_eq!(opened.sync(), Ok(written), "seed {seed}");
        assert_eq!(opened.tree().ends(At::Newest), Ok(Vec::new()), "seed {seed}: no epoch ended");
        assert_eq!(opened.durable(first), Ok(Durability::Lost), "seed {seed}");
        assert_eq!(opened.durable(Seq::new(2, 1)), Ok(Durability::Durable), "seed {seed}");
    }
    assert!(lost_whole > 0, "no seed lost the first commit");
}
