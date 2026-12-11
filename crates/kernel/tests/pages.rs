//! A checkpoint rests on no page of the data file whose write-back failed and was told to nobody who took it: it
//! writes again what it does not vouch for.

use crate::between;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Error, Hold};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::{File, System};
use hardwood_kernel::tree::{At, Db};
use hardwood_sim::Syncing;
use hardwood_sim::machine::{Machine, Name, Process, Turns};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;
const ALL: (std::ops::Bound<Vec<u8>>, std::ops::Bound<Vec<u8>>) =
    (std::ops::Bound::Unbounded, std::ops::Bound::Unbounded);

type Rows = Vec<(Vec<u8>, Vec<u8>)>;

fn joined(machine: &Machine) -> Hold<Process> {
    Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out")
}

/// Rows of short values, of values and of keys that are spilled, with every page they need.
fn fill(hold: &mut Hold<Process>, with: u8) -> Seq {
    hold.transact(|db| {
        for n in 0..120_u32 {
            db.put(b"t", &n.to_be_bytes(), &[with; 100])?;
        }
        for n in 0..6_u8 {
            db.put(b"large", &[n], &vec![with; 9000])?;
            db.put(b"long", &vec![n; 3000], &[with; 10])?;
        }
        Ok(())
    })
    .expect("it is committed")
    .0
}

fn rows(hold: &mut Hold<Process>) -> Vec<Rows> {
    hold.catch_up().expect("it follows");
    [b"t".as_slice(), b"large", b"long"]
        .map(|tree| hold.tree().scan(At::Newest, tree, &ALL, false, usize::MAX).expect("read"))
        .to_vec()
}

/// Every write-back of the data file that is under way fails, as Linux fails one, told to the descriptors open now.
/// What was not written is marked clean, and is in the cache still.
fn fails(machine: &Machine, seed: u64) {
    machine.draw_from(seed);
    machine.sync_as(Syncing::AsLinux);
    let mut data = machine.process().data().expect("asked");
    machine.refuse_next_sync(Name::Data);
    assert!(data.sync().is_err());
    machine.sync_as(Syncing::Refused);
}

/// A process commits, syncs the journal and is gone; its pages fail to be written back, told to nobody who goes on; one
/// that opened the file since takes checkpoints, and the system lets go of what it gave up on. After a loss of power
/// every commit answered durable is there.
#[test]
fn what_was_answered_durable_is_there_after_a_checkpoint_by_one_not_told() {
    let mut again = 0;
    for seed in 0..40 {
        // None of its own but the commit it found; or of commits of its own.
        for checkpoints in 0..5 {
            for before in [false, true] {
                let machine = Machine::new();
                let mut gone = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
                if before {
                    fill(&mut gone, 1);
                    gone.checkpoint().expect("it is taken");
                }
                fill(&mut gone, 2);
                gone.sync().expect("it is durable");
                fails(&machine, seed);
                // Attached throughout, and idle: the session goes on.
                let mut late = joined(&machine);
                drop(gone);
                let mut last = late.lock_file().committed();
                if checkpoints == 0 {
                    assert_eq!(late.checkpoint(), Ok(Some(last)), "seed {seed}");
                }
                for n in 0..checkpoints {
                    last = late.transact(|db| db.put(b"u", &[n], b"v").map(|_| ())).expect("committed").0;
                    match late.checkpoint() {
                        Ok(taken) => assert_eq!(taken, Some(last)),
                        // It was told of what it wrote again.
                        Err(refused) => panic!("seed {seed}, {checkpoints}: {refused:?}"),
                    }
                }
                let wanted = rows(&mut late);
                late.sync().expect("it is durable");
                machine.evict(Name::Data);
                // The checkpoint's own tree and space, as a recovery finds them, and not by the one kept before it.
                if checkpoints == 0 {
                    let words = late.lock_file().words(late.lock_file().state().in_use);
                    let mut found = Db::open(machine.process().data().expect("there")).expect("it opens");
                    assert_eq!(found.follow(words.committed, words.catalog, words.space), Ok(()), "seed {seed}");
                    assert_eq!(found.verify(Seq::NONE), Ok(()), "seed {seed}");
                }
                drop(late);
                machine.restart(seed);
                let mut opened = Hold::open(machine.process(), WHICH, LEAST)
                    .unwrap_or_else(|refused| panic!("seed {seed}, {checkpoints} checkpoints: {refused:?}"));
                assert_eq!(opened.lock_file().committed(), last, "seed {seed}, {checkpoints}");
                opened.tree().forget();
                assert_eq!(opened.tree().verify(Seq::NONE), Ok(()), "seed {seed}, {checkpoints}");
                assert_eq!(rows(&mut opened), wanted, "seed {seed}, {checkpoints}");
                again += 1;
            }
        }
    }
    assert!(again > 0);
}

/// The same, of a commit at the last place of its epoch, whose next would be the first of the epoch after: one that opened
/// the file since vouches for none of it, and its checkpoint, as a recovery finds it, is whole.
#[test]
fn a_commit_at_the_last_place_of_its_epoch_is_written_again() {
    for seed in 0..8 {
        for before in [false, true] {
            let machine = Machine::new();
            let mut gone = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
            if before {
                fill(&mut gone, 1);
                gone.checkpoint().expect("it is taken");
            }
            // As many commits made as a place holds, but one: the copy in use and the number say so, and the tree
            // follows them, as it follows another process's commit.
            let lock = gone.lock_file();
            let in_use = lock.state().in_use;
            let mut words = lock.words(in_use);
            words.committed = Seq::new(1, u32::MAX - 1);
            lock.write_words(in_use, &words);
            lock.store_committed(words.committed);
            let last = fill(&mut gone, 2);
            assert_eq!(last, Seq::new(1, u32::MAX));
            gone.sync().expect("it is durable");
            fails(&machine, seed);
            let mut late = joined(&machine);
            drop(gone);
            assert_eq!(late.checkpoint(), Ok(Some(last)), "seed {seed}, before {before}");
            let wanted = rows(&mut late);
            machine.evict(Name::Data);
            let words = late.lock_file().words(late.lock_file().state().in_use);
            let mut found = Db::open(machine.process().data().expect("there")).expect("it opens");
            let said = format!("seed {seed}, before {before}");
            assert_eq!(found.follow(words.committed, words.catalog, words.space), Ok(()), "{said}");
            assert_eq!(found.verify(Seq::NONE), Ok(()), "{said}");
            drop(late);
            machine.restart(seed);
            let mut opened = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
            assert_eq!(rows(&mut opened), wanted, "{said}");
        }
    }
}

/// What was given up on is let go of before the checkpoint is taken: it cannot be written again, and the session is to
/// be recovered, which makes it again from the journal.
#[test]
fn a_page_let_go_of_before_it_is_written_again_poisons_and_is_recovered() {
    let (mut poisoned, mut taken) = (0, 0);
    for seed in 0..40 {
        let machine = Machine::new();
        let mut gone = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        let last = fill(&mut gone, 2);
        gone.sync().expect("it is durable");
        let wanted = rows(&mut gone);
        fails(&machine, seed);
        drop(gone);
        let mut late = joined(&machine);
        machine.evict(Name::Data);
        match late.checkpoint() {
            Err(Error::Poisoned) => poisoned += 1,
            Ok(of) => {
                assert_eq!(of, Some(last));
                taken += 1;
            }
            Err(other) => panic!("seed {seed}: {other:?}"),
        }
        if late.lock_file().generation().poisoned {
            late.recover().expect("it recovers");
        }
        assert_eq!(rows(&mut late), wanted, "seed {seed}");
        late.checkpoint().expect("it is taken");
        drop(late);
        machine.restart(seed);
        let mut opened = Hold::open(machine.process(), WHICH, LEAST).expect("it recovers");
        assert_eq!(rows(&mut opened), wanted, "seed {seed}");
    }
    assert!(poisoned > 0, "{poisoned} poisoned, {taken} taken");
}

/// Counts the writes of a page and more that a machine's processes make: a short record of the journal is none.
#[derive(Default)]
struct Counting {
    writes: AtomicU64,
}

impl Turns for Counting {
    fn turn(&self, _machine: &Machine, _process: u64) {}

    fn sleep(&self, machine: &Machine, _process: u64, ready: &dyn Fn(&Machine) -> bool) {
        assert!(ready(machine));
    }

    fn dies_writing(&self, _machine: &Machine, _process: u64, sectors: usize) -> Option<usize> {
        self.writes.fetch_add(u64::from(sectors >= 8), Ordering::Relaxed);
        None
    }
}

/// A checkpointer that was open throughout writes nothing again, nor one that opened since and finds a checkpoint taken
/// since, nor one a second time: no page is written.
#[test]
fn what_is_vouched_for_is_not_written_again() {
    let counting = Arc::new(Counting::default());
    let machine = Machine::new().with_turns(counting.clone());
    let takes = |hold: &mut Hold<Process>| {
        let before = counting.writes.load(Ordering::Relaxed);
        hold.checkpoint().expect("it is taken");
        counting.writes.load(Ordering::Relaxed) - before
    };
    let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let mut early = joined(&machine);
    fill(&mut maker, 1);
    let mut late = joined(&machine);
    assert_eq!(takes(&mut maker), 0, "the maker vouches for all of it");
    assert_eq!(takes(&mut late), 0, "there is nothing newer");
    late.transact(|db| db.put(b"u", b"k", b"v").map(|_| ())).expect("it is committed");
    assert_eq!(takes(&mut late), 0, "the checkpoint since covers what it does not vouch for");
    fill(&mut maker, 2);
    assert_eq!(takes(&mut early), 0, "it opened the file before they were written");
    fill(&mut maker, 3);
    let mut later = joined(&machine);
    let again = takes(&mut later);
    assert!(again > 10, "{again} writes");
    fill(&mut maker, 4);
    assert_eq!(takes(&mut later), 0, "what was written since it wrote again it vouches for");
    // And reads nothing to find that out.
    fill(&mut maker, 5);
    early.catch_up().expect("it follows");
    early.tree().forget();
    let read = early.tree().store().pages_read();
    assert_eq!(takes(&mut early), 0);
    // But for the cursors, which the trim asks of.
    let read = early.tree().store().pages_read() - read;
    assert!(read <= 2, "it reads nothing of what it vouches for: {read} pages");
    // A process that recovered wrote what is since the checkpoint itself.
    fill(&mut maker, 6);
    maker.lock_file().poison();
    let mut recovered = joined(&machine);
    recovered.recover().expect("it recovers");
    assert_eq!(takes(&mut recovered), 0, "replayed by itself, with the others attached");
    fill(&mut recovered, 7);
    recovered.sync().expect("it syncs");
    drop((maker, early, late, later, recovered));
    machine.restart(0);
    let machine = machine.with_turns(counting.clone());
    let mut opened = Hold::open(machine.process(), WHICH, LEAST).expect("it recovers");
    opened.transact(|db| db.put(b"u", b"k", b"v").map(|_| ())).expect("it is committed");
    assert_eq!(takes(&mut opened), 0, "replayed by itself, with nobody there");
}

/// A process that opens the data file in the middle of a commit, at each of its calls, is not told of what was written of
/// that commit before: its checkpoint covers it all the same. Of a commit, and of the first of an epoch.
#[test]
fn a_commit_in_the_middle_of_which_the_file_was_opened_is_written_again() {
    let mut runs = 0;
    for begins in [false, true] {
        for at in 0.. {
            let mut more = true;
            // Its write-back fails as it was written, some of it and more.
            for seed in 0..3 {
                let machine = Machine::new();
                let mut gone = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
                fill(&mut gone, 1);
                gone.checkpoint().expect("it is taken");
                if begins {
                    gone.sync().expect("it syncs");
                    drop(gone);
                    machine.restart(0);
                    gone = Hold::open(machine.process(), WHICH, LEAST).expect("it recovers");
                }
                drop(gone);
                let process = between::process(&machine);
                let me = process.me();
                let mut writes = match begins {
                    true => Hold::open(process, WHICH, LEAST).expect("it joins"),
                    false => Hold::join(process, WHICH, LEAST, 1).expect("it joins"),
                };
                let late: Rc<RefCell<Option<Hold<Process>>>> = Rc::default();
                let (into, on) = (Rc::clone(&late), machine.clone());
                more = between::between(
                    me,
                    at,
                    move || {
                        // What is written of it is given up on, told to nobody who goes on.
                        fails(&on, seed);
                        *into.borrow_mut() = Some(joined(&on));
                    },
                    || {
                        fill(&mut writes, 2);
                    },
                );
                let Some(mut late) = late.borrow_mut().take() else { break };
                let last = writes.lock_file().committed();
                drop(writes);
                let wanted = rows(&mut late);
                assert_eq!(late.checkpoint(), Ok(Some(last)), "begins {begins}, opened at {at}, seed {seed}");
                late.transact(|db| db.put(b"u", b"k", b"v").map(|_| ())).expect("it is committed");
                let last = late.checkpoint().expect("it is taken");
                machine.evict(Name::Data);
                drop(late);
                machine.restart(seed);
                let said = format!("begins {begins}, opened at {at}, seed {seed}");
                let mut opened =
                    Hold::open(machine.process(), WHICH, LEAST).unwrap_or_else(|refused| panic!("{said}: {refused:?}"));
                assert_eq!(Some(opened.lock_file().committed()), last, "{said}");
                opened.tree().forget();
                assert_eq!(opened.tree().verify(Seq::NONE), Ok(()), "{said}");
                assert_eq!(rows(&mut opened), wanted, "{said}");
                runs += 1;
            }
            if !more {
                break;
            }
        }
    }
    assert!(runs > 200, "{runs}");
}

/// A page read and believed while the system still had what it had given up on, and let go of since, part of it written,
/// is read back whole before it is written again: believed, it would be written as it is.
#[test]
fn a_page_believed_before_it_was_torn_is_not_written_again_as_it_is() {
    let machine = Machine::new();
    let mut gone = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    gone.transact(|db| {
        // Of one value, most of a page, which no tear in it makes anything but another value.
        db.put(b"solo", b"k", &[0xA7; 1000])?;
        // So many pages that what was read of the first is kept in memory no longer.
        (0..8000_u32).try_for_each(|n| db.put(b"more", &n.to_be_bytes(), &[3; 200]).map(|_| ()))
    })
    .expect("it is committed");
    gone.sync().expect("it is durable");
    drop(gone);
    let mut late = joined(&machine);
    late.catch_up().expect("it follows");
    assert_eq!(late.tree().get(At::Newest, b"solo", b"k"), Ok(Some(vec![0xA7; 1000])));
    late.tree().scan(At::Newest, b"more", &ALL, false, usize::MAX).expect("read");
    let bytes = machine.bytes(Name::Data).expect("there");
    let at = bytes.windows(900).position(|value| value == [0xA7; 900]).expect("it is in a page") as u64;
    machine.process().data().expect("there").write(at.next_multiple_of(512), &[0; 512]).expect("torn");
    assert_eq!(late.checkpoint(), Err(Error::Poisoned));
    late.recover().expect("it recovers");
    assert_eq!(late.tree().get(At::Newest, b"solo", b"k"), Ok(Some(vec![0xA7; 1000])), "made again");
}

/// The same, and the one that goes on changes a row beside values it did not write: it vouches for the leaf it wrote, and
/// not for the values that leaf carries on, which lie where the one that is gone put them.
#[test]
fn a_value_carried_on_is_written_again_whatever_its_leaf_is() {
    for seed in 0..8 {
        for (changes, checkpoints) in [(1, 2), (1, 3), (3, 4)] {
            let machine = Machine::new();
            let mut gone = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
            fill(&mut gone, 1);
            gone.checkpoint().expect("it is taken");
            fill(&mut gone, 2);
            gone.sync().expect("it is durable");
            fails(&machine, seed);
            let mut late = joined(&machine);
            drop(gone);
            for round in 0..checkpoints {
                // The journal goes on into other segments, and is trimmed past what the values could be made from.
                for n in 0..5 {
                    late.transact(|db| db.put(b"pad", &[n], &vec![round; 300 << 10]).map(|_| ())).expect("committed");
                }
                for n in 0..changes {
                    late.transact(|db| db.put(b"large", &[n, round], b"beside").map(|_| ())).expect("committed");
                }
                assert!(late.checkpoint().expect("no sync of its own failed").is_some(), "seed {seed}");
            }
            let wanted = rows(&mut late);
            late.sync().expect("it is durable");
            machine.process().sync_directory().expect("it is synced");
            assert!(!machine.names().contains(&Name::Segment(0)), "{checkpoints}: it is trimmed");
            machine.evict(Name::Data);
            drop(late);
            machine.restart(seed);
            let mut opened = Hold::open(machine.process(), WHICH, LEAST)
                .unwrap_or_else(|refused| panic!("seed {seed}, {changes}: {refused:?}"));
            assert!(rows(&mut opened) == wanted, "seed {seed}, {changes}");
        }
    }
}
