//! A checkpoint rests on no page of the data file whose write-back failed and was told to nobody who took it: it
//! writes again what it does not vouch for.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Error, Hold};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::{File, System};
use hardwood_kernel::tree::At;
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
        for checkpoints in 1..5 {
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
                let mut last = Seq::NONE;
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
}
