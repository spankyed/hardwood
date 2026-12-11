//! A write whose closure panics, the panic caught: the writer lock is let go, nothing of the write is kept, and the
//! process goes on. And a checkpoint that never waits for the writer lock.

mod hooked;

use std::ops::Bound;
use std::panic::{AssertUnwindSafe, catch_unwind};

use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Error, Hold};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::{How, Lock, System};
use hardwood_kernel::tree::At;
use hardwood_sim::machine::{Machine, Process};
use hardwood_sim::schedule::{self, Deaths, Part};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;

type Rows = Vec<(Vec<u8>, Vec<u8>)>;
type Run = (u64, u64);
type Held = (Vec<Run>, Vec<(u64, Run)>, u64);

fn rows(hold: &mut Hold<Process>) -> Rows {
    hold.catch_up().expect("it follows");
    hold.tree().scan(At::Newest, b"t", &(Bound::Unbounded, Bound::Unbounded), false, usize::MAX).unwrap_or_default()
}

/// What a process has of the space: what is free, what waits, and how far pages are given out.
fn space(hold: &mut Hold<Process>) -> Held {
    let tree = hold.tree();
    let mut queued: Vec<_> = tree.space().queued().collect();
    queued.sort_unstable();
    (tree.space().free().collect(), queued, tree.store().end())
}

fn put(hold: &mut Hold<Process>, n: u32) -> Seq {
    hold.transact(|db| db.put(b"t", &n.to_be_bytes(), &[n as u8; 3000]).map(|_| ())).expect("it is committed").0
}

/// A write of many puts, which spills, that panics once it has made `puts` of them.
fn panics(hold: &mut Hold<Process>, puts: u32) {
    let mut spilled = 0;
    let caught = catch_unwind(AssertUnwindSafe(|| {
        hold.transact(|db| {
            for n in 0..puts {
                db.put(b"t", &(1000 + n).to_be_bytes(), &[9; 3000])?;
            }
            spilled = db.spilled_pages().len();
            panic!("a bug in the caller's");
            #[allow(unreachable_code)]
            Ok(())
        })
    }));
    assert!(caught.is_err());
    assert_eq!(spilled > 0, puts > 0, "it spilled");
}

/// A write whose closure panics leaves no write open: the process is not writing, and a write held open is begun and
/// given up, as is one after it.
#[test]
fn a_write_that_panics_leaves_none_open() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    hold.tree().set_bound(0);
    for puts in [0, 400] {
        panics(&mut hold, puts);
        assert!(!hold.writing(), "{puts} puts");
        hold.begin().unwrap_or_else(|refused| panic!("{puts} puts: {refused:?}"));
        hold.give_up().expect("it is given up");
        hold.begin().expect("another is begun");
        hold.give_up().expect("it is given up");
    }
}

/// Wherever in a run a write panics, the first of the database's included: the next write of this process and of
/// another are made, the rows are those of the commits made, and the space is as it is where nothing panicked.
#[test]
fn a_write_that_panics_is_let_go_of_and_the_process_goes_on() {
    for after in 0..4u32 {
        for puts in [0, 400] {
            let run = |panicking: bool| {
                let machine = Machine::new();
                let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
                hold.tree().set_bound(0);
                let mut other = None;
                for n in 0..4 {
                    if panicking && n == after {
                        panics(&mut hold, puts);
                        assert!(!hold.lock_file().generation().poisoned);
                    }
                    put(&mut hold, n);
                    let other = other
                        .get_or_insert_with(|| Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out"));
                    put(other, 100 + n);
                }
                let mut other = other.expect("it joined");
                assert!(!hold.tree().is_abandoned() && !other.tree().is_abandoned(), "only a write that unwinds is");
                assert_eq!(rows(&mut hold), rows(&mut other));
                assert_eq!(space(&mut hold), space(&mut other));
                hold.checkpoint().expect("it is taken");
                (rows(&mut hold), space(&mut hold), hold.lock_file().committed())
            };
            assert_eq!(run(true), run(false), "after {after}, {puts} puts");
        }
    }
}

/// A process that panicked and makes no more writes has left nothing in another's way, nor in recovery's.
#[test]
fn another_process_writes_after_one_panicked_and_recovery_comes_to_it() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    hold.tree().set_bound(0);
    put(&mut hold, 0);
    let mut other = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    panics(&mut hold, 400);
    assert_eq!(rows(&mut hold).len(), 1, "what was committed is read");
    let last = put(&mut other, 1);
    let wanted = rows(&mut other);
    drop((hold, other));
    machine.restart(0);
    let mut opened = Hold::open(machine.process(), WHICH, LEAST).expect("it recovers");
    assert!(opened.lock_file().committed() <= last);
    if opened.lock_file().committed() == last {
        assert_eq!(rows(&mut opened), wanted);
    }
}

/// A checkpoint that does not wait is not taken while another process holds the writer lock, and is when it does
/// not: it neither waits nor fails.
#[test]
fn a_checkpoint_that_does_not_wait_is_not_taken_while_another_writes() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let last = put(&mut hold, 0);
    let mut writing = machine.process();
    assert_eq!(writing.lock(Lock::Writer, How::Exclusive, false), Ok(true));
    assert_eq!(hold.checkpoint_unless_writing(), Ok(None));
    assert_eq!(hold.lock_file().checkpoints().0, Seq::NONE);
    writing.unlock(Lock::Writer).expect("let go");
    assert_eq!(hold.checkpoint_unless_writing(), Ok(Some(last)));
    assert_eq!(hold.lock_file().checkpoints().0, last);
}

/// It waits for the writer lock at none of its steps, and where another process holds it as it asks, it goes no
/// further: what it did up to there is as a checkpointer's that died there, and once its record is published, it is
/// taken though the journal is not trimmed.
#[test]
fn a_checkpoint_that_does_not_wait_goes_no_further_than_where_another_writes() {
    use std::cell::{Cell, RefCell};

    use crate::hooked::{Call, Hooked};
    for step in 1..=7 {
        let machine = Machine::new();
        let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        for n in 0..6 {
            maker.transact(|db| db.put(b"t", &[n], &[n; 600 << 10]).map(|_| ())).expect("it is committed");
        }
        maker.checkpoint().expect("it is taken");
        let last = put(&mut maker, 9);
        let (before, first) = (maker.lock_file().checkpoints().0, machine.process().segments().expect("listed")[0]);
        let (asked, counting) = (Cell::new(0), Cell::new(false));
        let writing = RefCell::new(machine.process());
        let hooked = Hooked::new(machine.process(), |call| {
            let Call::Locking(Lock::Writer, wait) = call else { return };
            if counting.get() {
                assert!(!wait, "it waits at step {}", asked.get() + 1);
                asked.set(asked.get() + 1);
                if asked.get() == step {
                    assert_eq!(writing.borrow_mut().lock(Lock::Writer, How::Exclusive, false), Ok(true));
                }
            }
        });
        let mut hold = Hold::join(hooked, WHICH, LEAST, 1).expect("it is joined");
        counting.set(true);
        let taken = hold.checkpoint_unless_writing();
        counting.set(false);
        // Its second step is a round that appends again what it cannot vouch for and makes it durable, which no record
        // carries, so its third looks and takes the lock to vouch for it (D2c). Its record is appended at its fourth,
        // published at its fifth; its sixth trims, and its seventh gives back what is free. Where another writes as
        // the third asks, the record is left to the writer, the sync's own look finds the lock held too, and the
        // fourth is refused: two asks more.
        let wanted = if step >= 6 { Some(last) } else { None };
        let asks = if step == 3 { step + 2 } else { step };
        assert_eq!((taken, asked.get()), (Ok(wanted), asks), "another writes at step {step}");
        assert_eq!(hold.vouched(), u64::from(step > 3), "step {step}");
        assert_eq!(hold.lock_file().checkpoints().0, wanted.unwrap_or(before), "step {step}");
        let trimmed = machine.process().segments().expect("listed")[0] > first;
        assert_eq!(trimmed, step == 7, "step {step}");
        writing.borrow_mut().unlock(Lock::Writer).expect("let go");
        // Whatever was left, the next goes on from it.
        let next = put(&mut maker, 10);
        assert_eq!(maker.checkpoint(), Ok(Some(next)), "step {step}");
        drop((hold, maker));
        machine.restart(0);
        let mut opened = Hold::open(machine.process(), WHICH, LEAST).expect("it recovers");
        assert_eq!((opened.lock_file().committed(), rows(&mut opened).len()), (next, 8), "step {step}");
    }
}

/// How many checkpoints the part that checkpoints asks for, at most, while the other writes: its loop ends there
/// if the writing never does, where it would otherwise ask, and keep each answer, for ever.
const LOOKS: usize = 8192;

/// Sets the flag the checkpointing part waits on as the writing part ends, finished or panicked: a panic in it
/// fails the run, where the other would otherwise ask for ever.
struct Over(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Drop for Over {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Given up at whichever of its steps another process is writing, such a checkpoint leaves the database as a
/// checkpointer's death there does: every write is made, and what is there at the end is opened and whole.
#[test]
fn a_checkpoint_given_up_at_any_step_leaves_every_write_made() {
    let (mut taken, mut given_up, mut most) = (0, 0, 0);
    for seed in 0..48 {
        let machine = Machine::new();
        drop(Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made"));
        let answers = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let into = std::sync::Arc::clone(&answers);
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let over = std::sync::Arc::clone(&done);
        let parts: Vec<Part> = vec![
            Box::new(move |process: &mut Process| {
                let _over = Over(done);
                let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
                for n in 0..12u32 {
                    // Away from the lock a while, for some checkpoints to be taken and others to meet a write.
                    for _ in 0..(seed % 8) * 6 {
                        let _ = hold.system().segments();
                    }
                    hold.transact(|db| db.put(b"t", &n.to_be_bytes(), &[1; 3000]).map(|_| ())).expect("committed");
                }
                hold.sync().expect("it syncs");
            }),
            Box::new(move |process: &mut Process| {
                let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
                while !over.load(std::sync::atomic::Ordering::SeqCst) {
                    let asked = into.lock().expect("held").len();
                    assert!(asked < LOOKS, "a checkpoint was asked for {LOOKS} times and the writes were not over");
                    let answer: Result<_, Error> = hold.checkpoint_unless_writing();
                    into.lock().expect("held").push(answer);
                }
            }),
        ];
        let outcome = schedule::run(&machine, seed, Deaths::None, parts);
        assert_eq!(outcome.finding, None, "seed {seed}");
        most = most.max(answers.lock().expect("held").len());
        for answer in answers.lock().expect("held").iter() {
            match answer {
                Ok(Some(_)) => taken += 1,
                Ok(None) => given_up += 1,
                Err(refused) => panic!("seed {seed}: {refused:?}"),
            }
        }
        machine.restart(seed);
        let mut opened = Hold::open(machine.process(), WHICH, LEAST).expect("it recovers");
        assert_eq!(rows(&mut opened).len(), 12, "seed {seed}");
    }
    eprintln!("not waiting: {taken} taken, {given_up} not; at most {most} asked for in a run");
    assert!(taken > 0 && given_up > 0);
    assert!(most <= LOOKS / 4, "{most} checkpoints asked for in a run, against a bound of {LOOKS}");
}
