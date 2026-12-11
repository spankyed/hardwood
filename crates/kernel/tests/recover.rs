//! Opening a database over the simulated machine: one nobody has open is recovered to a commit no older than the
//! durable number and no newer than the last, with exactly that commit's rows; one somebody has open is joined;
//! recovery starts from the newest checkpoint whose tree verifies, falls back to the one before, and refuses the
//! database if neither does; and the next write begins the session's epoch where the history ended.

use crate::chain;
use std::collections::BTreeMap;

use hardwood_format::file::Header;
use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Durability, Error, Hold};
use hardwood_kernel::journal::{self, LEAST, Place};
use hardwood_kernel::store;
use hardwood_kernel::system::{File, System};
use hardwood_kernel::tree::{self, At};
use hardwood_sim::machine::{Machine, Name, Process};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;
const ALL: (std::ops::Bound<Vec<u8>>, std::ops::Bound<Vec<u8>>) =
    (std::ops::Bound::Unbounded, std::ops::Bound::Unbounded);

type Rows = Vec<(Vec<u8>, Vec<u8>)>;

fn rows(hold: &mut Hold<Process>) -> Rows {
    match hold.tree().scan(At::Newest, b"t", &ALL, false, usize::MAX) {
        Err(hardwood_kernel::tree::Error::NoSuchTree) => Vec::new(),
        rows => rows.expect("it is read"),
    }
}

/// A database with `commits` commits of a row each, of `len` bytes, synced after `synced` of them: what each
/// commit's rows are.
fn committed(machine: &Machine, commits: u8, synced: u8, len: usize) -> (Hold<Process>, BTreeMap<Seq, Rows>) {
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let mut each = BTreeMap::from([(Seq::new(1, 1), Vec::new())]);
    for n in 0..commits {
        let (seq, ()) = hold.transact(|db| db.put(b"t", &[n], &vec![n; len]).map(|_| ())).expect("it is committed");
        each.insert(seq, rows(&mut hold));
        if n + 1 == synced {
            hold.sync().expect("it syncs");
        }
    }
    (hold, each)
}

#[test]
fn a_database_nobody_has_open_is_recovered_to_a_commit_no_older_than_the_durable_one() {
    let (mut beyond, mut at_durable) = (0, 0);
    for seed in 0..48 {
        let machine = Machine::new();
        // Small rows: several records to a sector, so that a crash keeps some unsynced ones whole and loses others.
        let (hold, each) = committed(&machine, 8, 4, 8);
        let (durable, last) = (hold.lock_file().durable(), *each.keys().last().expect("there are commits"));
        assert_eq!(durable, Seq::new(1, 5));
        machine.restart(seed);
        let mut opened = Hold::open(machine.process(), WHICH, LEAST).expect("it is recovered");
        let lock = opened.lock_file();
        let at = lock.committed();
        assert!(durable <= at && at <= last, "seed {seed}: recovered to {at:?}");
        // What is published durable is no more than was, and no more than recovery came to. It may be less: a record
        // carries the durable number known when it was appended, and the last one read may be from before the
        // sync. The session's first sync finds the rest.
        assert!(
            lock.durable() <= durable && lock.durable() <= at,
            "seed {seed}: {:?} published durable",
            lock.durable()
        );
        assert_eq!((lock.pending_epoch(), lock.epoch()), (Some(2), None));
        assert_eq!(lock.generation().number, 1);
        assert_eq!(rows(&mut opened), each[&at], "seed {seed}: the commit's rows, and no part of another's");
        if at > durable {
            beyond += 1;
        } else {
            at_durable += 1;
        }
        // The next write begins epoch 2, whose commit says epoch 1 ended where recovery came to.
        let (first, ()) = opened.transact(|db| db.put(b"t", b"after", b"it").map(|_| ())).expect("it is committed");
        assert_eq!(first, Seq::new(2, 2));
        assert_eq!(opened.tree().ends(At::Newest), Ok(vec![(1, at.place(), 2)]));
        opened.sync().expect("it syncs");
        assert_eq!(opened.durable(at), Ok(Durability::Durable), "seed {seed}");
        assert_eq!(opened.durable(Seq::new(1, at.place() + 1)), Ok(Durability::Lost), "seed {seed}");
    }
    // A crash keeps some commits no sync covered, and loses them all, each now and then.
    assert!(beyond > 0 && at_durable > 0, "{beyond} beyond the durable number, {at_durable} at it");
}

#[test]
fn a_database_somebody_has_open_is_joined_and_not_recovered() {
    let machine = Machine::new();
    let (mut first, each) = committed(&machine, 3, 0, 300);
    let mut second = Hold::open(machine.process(), WHICH, LEAST).expect("it is joined");
    // Joined: the lock file is as the first left it, nothing laid out again, no epoch pending.
    assert_eq!(second.lock_file().generation().number, 0);
    assert_eq!(second.lock_file().epoch(), Some((1, false)));
    assert_eq!(second.catch_up(), Ok(*each.keys().last().expect("there are commits")));
    assert_eq!(rows(&mut second), rows(&mut first));
}

#[test]
fn recovery_starts_from_the_newest_checkpoint_and_replays_after_it() {
    for seed in 0..12 {
        let machine = Machine::new();
        let (mut hold, mut each) = committed(&machine, 4, 0, 300);
        let checkpoint = hold.checkpoint().expect("it is taken").expect("there is something newer");
        let places = hold.lock_file().checkpoint_places();
        for n in 10..14u8 {
            let (seq, ()) = hold.transact(|db| db.put(b"t", &[n], &[n; 300]).map(|_| ())).expect("it is committed");
            each.insert(seq, rows(&mut hold));
        }
        machine.restart(seed);
        let mut opened = Hold::open(machine.process(), WHICH, LEAST).expect("it is recovered");
        let at = opened.lock_file().committed();
        assert!(at >= checkpoint, "seed {seed}");
        assert_eq!(rows(&mut opened), each[&at], "seed {seed}");
        assert_eq!(opened.lock_file().checkpoints(), (checkpoint, Seq::NONE));
        // Where the checkpoint's commit's record ends, as the run before published it.
        assert_eq!(opened.lock_file().checkpoint_places(), places, "seed {seed}");
    }
}

/// A page the newest checkpoint's tree has that is not what its parent says: recovery takes the one before and
/// replays further, and stands on that one alone: the one that did not verify is not the one before the next.
#[test]
fn a_newest_checkpoint_that_does_not_verify_is_passed_over_for_the_one_before() {
    let machine = Machine::new();
    let (mut hold, mut each) = committed(&machine, 3, 0, 300);
    let first = hold.checkpoint().expect("it is taken").expect("there is something newer");
    for n in 10..13u8 {
        let (seq, ()) = hold.transact(|db| db.put(b"t", &[n], &[n; 300]).map(|_| ())).expect("it is committed");
        each.insert(seq, rows(&mut hold));
    }
    let first_at = hold.lock_file().checkpoint_places().0;
    hold.checkpoint().expect("it is taken").expect("there is something newer");
    let last = *each.keys().last().expect("there are commits");
    // The newest checkpoint's catalog root, written over: what its sync was to put there is not there.
    let root = hold.lock_file().words(hold.lock_file().state().in_use).catalog.expect("it has trees").0;
    let mut data = machine.process().data().expect("it is there");
    data.write(root.page.get() * u64::from(PAGE) + 100, &[0xEE; 8]).expect("it is written");
    drop(hold);
    machine.restart(0);
    let mut opened = Hold::open(machine.process(), WHICH, LEAST).expect("it falls back");
    assert_eq!(opened.lock_file().committed(), last);
    assert_eq!(rows(&mut opened), each[&last]);
    assert_eq!(opened.lock_file().checkpoints(), (first, Seq::NONE));
    assert_eq!(opened.lock_file().checkpoint_places(), (first_at, Place::head(0)));
    let third = opened.checkpoint().expect("it is taken").expect("there is something newer");
    assert_eq!(opened.lock_file().checkpoints(), (third, first));
}

/// Each page's number, from the first, that differs between two copies of the file.
fn written_between(before: &[u8], after: &[u8]) -> Vec<u64> {
    let page = PAGE as usize;
    (1..after.len() / page)
        .filter(|n| before.get(n * page..(n + 1) * page) != Some(&after[n * page..(n + 1) * page]))
        .map(|n| n as u64)
        .collect()
}

/// The newest checkpoint's catalog and space are whole, and a page under them written since the checkpoint before
/// is not what its parent says: only walking the tree finds it, and recovery falls back and replays.
#[test]
fn a_newest_checkpoint_damaged_only_below_its_root_is_passed_over() {
    let machine = Machine::new();
    let (mut hold, mut each) = committed(&machine, 3, 0, 300);
    hold.checkpoint().expect("it is taken").expect("there is something newer");
    let at_first = machine.bytes(Name::Data).expect("it is there");
    for n in 10..13u8 {
        let (seq, ()) = hold.transact(|db| db.put(b"t", &[n], &[n; 300]).map(|_| ())).expect("it is committed");
        each.insert(seq, rows(&mut hold));
    }
    hold.checkpoint().expect("it is taken").expect("there is something newer");
    let last = *each.keys().last().expect("there are commits");
    let copy = hold.lock_file().words(hold.lock_file().state().in_use);
    let catalog = copy.catalog.expect("it has trees").0.page.get();
    let file = machine.bytes(Name::Data).expect("it is there");
    let space: Vec<u64> = copy
        .space
        .map(|spill| chain::pages(&file, spill, u64::from(PAGE)))
        .into_iter()
        .flatten()
        .map(|(page, _)| page)
        .collect();
    let under: Vec<u64> = written_between(&at_first, &file)
        .into_iter()
        .filter(|page| *page != catalog && !space.contains(page))
        .collect();
    assert!(!under.is_empty());
    let mut data = machine.process().data().expect("it is there");
    for page in &under {
        data.write(page * u64::from(PAGE) + 100, &[0xEE; 8]).expect("it is written");
    }
    data.sync().expect("it syncs");
    drop(hold);
    machine.restart(0);
    let mut opened = Hold::open(machine.process(), WHICH, LEAST).expect("it falls back");
    assert_eq!(opened.lock_file().committed(), last);
    assert_eq!(rows(&mut opened), each[&last]);
}

/// What is published durable is the durable number the last record read carries when that is later than the
/// checkpoint's commit, with where its record ends; here every record is on the medium, and the last carries the
/// commit before it. The second sync finds a write of another process's holding the lock and leaves the record that
/// would vouch for the second commit to it, and both end first (D2c); the first sync's vouch lies before the second
/// commit, and carries the first.
#[test]
fn what_recovery_publishes_durable_is_what_the_last_record_carries() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let (first, ()) = hold.transact(|db| db.put(b"t", b"a", b"1").map(|_| ())).expect("it is committed");
    assert_eq!(hold.sync(), Ok(first));
    let at = hold.lock_file().durable_at();
    let (second, ()) = hold.transact(|db| db.put(b"t", b"b", b"2").map(|_| ())).expect("it is committed");
    let mut writing = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
    writing.begin().expect("a write is open");
    assert_eq!(hold.sync(), Ok(second));
    assert_eq!(hold.vouched(), 1, "the first sync's, and not the second's");
    drop((hold, writing));
    machine.restart(0);
    let opened = Hold::open(machine.process(), WHICH, LEAST).expect("it is recovered");
    let lock = opened.lock_file();
    assert_eq!((lock.committed(), lock.durable(), lock.durable_at()), (second, first, at));
}

/// No checkpoint verifies: with the journal whole the database is replayed from empty, and with it trimmed there is
/// nothing to start from.
#[test]
fn a_database_whose_checkpoints_do_not_verify_is_replayed_whole_or_refused() {
    for trimmed in [false, true] {
        let machine = Machine::new();
        let (mut hold, mut each) = committed(&machine, 2, 0, 300);
        for round in 0..2u8 {
            hold.checkpoint().expect("it is taken");
            for n in 0..4u8 {
                let size = if trimmed { 300 << 10 } else { 300 };
                let (seq, ()) =
                    hold.transact(|db| db.put(b"t", &[n], &vec![round; size]).map(|_| ())).expect("it is committed");
                each.insert(seq, rows(&mut hold));
            }
        }
        hold.checkpoint().expect("it is taken");
        assert_eq!(machine.names().contains(&Name::Segment(0)), !trimmed);
        // Every page a commit wrote, written over: no checkpoint's tree is what it says.
        let mut data = machine.process().data().expect("it is there");
        for page in 1..data.len() / u64::from(PAGE) {
            data.write(page * u64::from(PAGE) + 100, &[0xEE; 8]).expect("it is written");
        }
        data.sync().expect("it is synced");
        // A deletion that is not synced can be undone by the loss of power, and the journal is whole then.
        machine.process().sync_directory().expect("it is synced");
        drop(hold);
        machine.restart(0);
        let opened = Hold::open(machine.process(), WHICH, LEAST);
        if trimmed {
            assert_eq!(opened.map(|_| ()), Err(Error::NoCheckpoint));
            continue;
        }
        let mut opened = opened.expect("it is replayed");
        let last = *each.keys().last().expect("there are commits");
        assert_eq!(rows(&mut opened), each[&last]);
        assert_eq!(opened.lock_file().checkpoints(), (Seq::NONE, Seq::NONE));
    }
}

/// A maker that dies at any of its calls leaves either a database that opens, if its data file came to have a
/// header, or one the next maker makes, over whatever it left: nothing a person must clear. A second maker that
/// waits for the first does not make over it.
#[test]
fn a_maker_that_dies_at_any_call_leaves_a_database_that_opens_or_is_made_again() {
    use hardwood_sim::schedule::{self, Deaths, Ended, Part};
    let (mut made, mut not) = (0, 0);
    for call in 0.. {
        let machine = Machine::new();
        let part: Part = Box::new(|process: &mut Process| {
            let _ = Hold::make(process, PAGE, WHICH, LEAST, 1);
        });
        let outcome = schedule::run(&machine, 1, Deaths::At { nth: 0, call }, vec![part]);
        let ended = *outcome.ended.values().next().expect("it ran");
        for (lock, process) in machine.held_by_the_dead() {
            machine.let_go(lock, process);
        }
        let header = machine.process().data().is_ok_and(|data| {
            let mut first = [0; 8];
            data.copy_out(0, &mut first).is_ok() && first != [0; 8]
        });
        let mut hold = match Hold::make(machine.process(), PAGE, WHICH, LEAST, 1) {
            Ok(hold) => {
                assert!(!header, "call {call}: made over a database that was made");
                not += 1;
                hold
            }
            Err(Error::Tree(hardwood_kernel::tree::Error::Store(hardwood_kernel::store::Error::NotEmpty))) => {
                assert!(header, "call {call}: refused to make where nothing was made");
                made += 1;
                Hold::open(machine.process(), WHICH, LEAST).unwrap_or_else(|error| panic!("call {call}: {error:?}"))
            }
            Err(other) => panic!("call {call}: {other:?}"),
        };
        hold.transact(|db| db.put(b"t", b"k", b"v")).unwrap_or_else(|error| panic!("call {call}: {error:?}"));
        if ended == Ended::Finished {
            break;
        }
    }
    assert!(made > 0 && not > 0, "{made} made, {not} made again");
}

/// What is there and is not a database not yet made is not made over: a data file that does not read, whatever of it is
/// changed, and one that is gone or whose header is zeros beside a journal with records. Nothing of it is touched.
#[test]
fn what_is_there_is_not_made_over() {
    let database = || {
        let machine = Machine::new();
        let (hold, _) = committed(&machine, 2, 0, 300);
        drop(hold);
        machine.restart(0);
        machine
    };
    let made_over = |machine: &Machine, at: &str| {
        let names = machine.names();
        let before: Vec<_> = names.iter().map(|name| machine.bytes(*name)).collect();
        let refused = Hold::make(machine.process(), PAGE, [9; 16], LEAST, 1).map(|_| ());
        let after: Vec<_> = names.iter().map(|name| machine.bytes(*name)).collect();
        assert!(before == after && machine.names() == names, "{at}: something is not as it was: {refused:?}");
        refused.expect_err("it is not made over")
    };
    for byte in 0..Header::BYTES as u64 {
        let machine = database();
        let mut data = machine.process().data().expect("it is there");
        let mut was = [0];
        data.copy_out(byte, &mut was).expect("it is read");
        data.write(byte, &[was[0] ^ 0x10]).expect("it is written");
        let refused = made_over(&machine, &format!("byte {byte}"));
        assert!(matches!(refused, Error::Tree(tree::Error::Store(store::Error::NotADatabase(_)))), "{refused:?}");
    }
    let machine = database();
    let refused = made_over(&machine, "whole");
    assert_eq!(refused, Error::Tree(tree::Error::Store(store::Error::NotEmpty)));
    // The header's sector read as zeros, with pages and a journal past it.
    let machine = database();
    let mut data = machine.process().data().expect("it is there");
    data.write(0, &[0; Header::BYTES]).expect("it is written");
    assert_eq!(made_over(&machine, "zeros"), Error::Journal(journal::Error::Used(0)));
}

/// A recovery from the empty database lays everything out in the file there is: however many there are, with no checkpoint
/// between, the file is no longer than it was.
#[test]
fn a_recovery_from_the_empty_database_lays_out_the_file_again() {
    let machine = Machine::new();
    let (hold, _) = committed(&machine, 40, 0, 900);
    drop(hold);
    let mut lengths = Vec::new();
    for round in 0..6 {
        machine.restart(round);
        let mut opened = Hold::open(machine.process(), WHICH, LEAST).expect("it is recovered");
        assert_eq!(opened.lock_file().checkpoints(), (Seq::NONE, Seq::NONE));
        opened.transact(|db| db.put(b"t", b"again", &[round as u8; 900]).map(|_| ())).expect("it is committed");
        opened.sync().expect("it is synced");
        lengths.push(machine.bytes(Name::Data).expect("it is there").len() / PAGE as usize);
    }
    assert!(lengths.iter().all(|pages| *pages == lengths[0]), "{lengths:?} pages");
}
