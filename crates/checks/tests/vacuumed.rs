//! The vacuum (`docs/design.md`, Giving space back) stopped in the middle of a step, and a vacuum that takes none.
//!
//! A step is a commit of its own, taken by a checkpoint that waits: what it moves is copied below its ceiling and the
//! tail it leaves is cut off once nothing holds it. Here the process taking it dies, or the power is lost, at each of the
//! checkpoint's calls in turn, alone or with another process attached that goes on. Read from the file after each: every
//! page is exactly one of the newest commit's, waiting, or free, so a page a step copied is reached from one commit and
//! never also free, and every tree reads as it did; and the steps after it finish the work.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;
use std::sync::Arc;

use hardwood_checks::walk::{Said, Walked, accounted, pages_under, walk};
use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{GIVES_BACK, Hold};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::System as _;
use hardwood_kernel::tree::At;
use hardwood_sim::machine::{Machine, Name, Process, Turns};

const WHICH: [u8; 16] = *b"vacuumed, killed";
const PAGE: u64 = 4096;
const ALL: (Bound<Vec<u8>>, Bound<Vec<u8>>) = (Bound::Unbounded, Bound::Unbounded);
/// Pages a step moves at most: few, so that a file of a few hundred pages has steps to take.
const MOVES: u64 = 16;

type Trees = BTreeMap<Vec<u8>, Vec<(Vec<u8>, Vec<u8>)>>;

/// How a step is stopped.
#[derive(Clone, Copy, Debug)]
enum Stop {
    /// The process taking it dies, alone: the next to open recovers.
    Dies,
    /// The process taking it dies, and another attached goes on, mending what it left.
    DiesBeside,
    /// The power is lost, as the seed says of what each file keeps.
    Power(u64),
}

thread_local! {
    /// The process to stop, at which of its calls from zero, and how.
    static STOPS: Cell<Option<(u64, u64, Stop)>> = const { Cell::new(None) };
    static CALLS: Cell<u64> = const { Cell::new(0) };
}

/// A schedule that stops one process at one of its calls: it dies there, or the machine loses power.
struct Stopping;

impl Turns for Stopping {
    fn turn(&self, machine: &Machine, process: u64) {
        let Some((of, at, how)) = STOPS.get() else { return };
        if of != process {
            return;
        }
        let call = CALLS.get();
        CALLS.set(call + 1);
        if call == at {
            STOPS.set(None);
            match how {
                Stop::Dies | Stop::DiesBeside => machine.kill(process),
                Stop::Power(seed) => machine.restart(seed),
            }
        }
    }

    fn sleep(&self, machine: &Machine, process: u64, ready: &dyn Fn(&Machine) -> bool) {
        assert!(ready(machine), "process {process} sleeps, and nothing else runs");
    }
}

/// Run `run`, stopping the process numbered `of` at its call numbered `at` as `how` says: whether it made that many.
fn stopped(of: u64, at: u64, how: Stop, run: impl FnOnce()) -> bool {
    CALLS.set(0);
    STOPS.set(Some((of, at, how)));
    run();
    STOPS.take().is_none()
}

fn let_go(machine: &Machine) {
    for (lock, of) in machine.held_by_the_dead() {
        machine.let_go(lock, of);
    }
}

/// Every tree but the kernel's own, whose names begin with a zero byte, as the newest commit `hold` has caught up to
/// reads it.
fn read(hold: &mut Hold<Process>, said: &str) -> Trees {
    hold.catch_up().unwrap_or_else(|failed| panic!("{said}: it does not follow: {failed:?}"));
    let db = hold.tree();
    let names = db.trees(At::Newest).unwrap_or_else(|failed| panic!("{said}: {failed:?}"));
    names
        .into_iter()
        .filter(|name| name.first() != Some(&0))
        .map(|name| match db.scan(At::Newest, &name, &ALL, false, usize::MAX) {
            Ok(rows) => (name, rows),
            Err(failed) => panic!("{said}: {failed:?}"),
        })
        .collect()
}

/// Read from the file, every page before its end is exactly one of the newest commit's, waiting, or free, as `hold`
/// says, which has caught up: what the newest commit reaches, walked from the bytes.
fn accounted_for(machine: &Machine, hold: &mut Hold<Process>, said: &str) -> Walked {
    hold.catch_up().unwrap_or_else(|failed| panic!("{said}: it does not follow: {failed:?}"));
    let file = machine.bytes(Name::Data).expect("there is data");
    let lock = hold.lock_file();
    let words = lock.words(lock.state().in_use);
    let newest = walk(&file, words.catalog).unwrap_or_else(|failed| panic!("{said}: {failed}"));
    let db = hold.tree();
    let space = words.space.map(|space| (space.page.get(), space.len.div_ceil(PAGE)));
    let mut waiting = BTreeSet::new();
    for (_, (first, pages)) in db.space().queued() {
        waiting.extend(first..first + pages);
    }
    for (_, child, level) in db.dropped().collect::<Vec<_>>() {
        waiting.extend(pages_under(&file, &child, level).unwrap_or_else(|failed| panic!("{said}: {failed}")));
    }
    let said_of = Said { end: db.store().end(), free: db.space().free_and_out(), waiting, space };
    accounted(&newest, &[], &said_of).unwrap_or_else(|failed| panic!("{said}: {failed}"));
    newest
}

/// Rows low in the file, a tree of `hole` rows after them and rows after that, the tree dropped and two commits made
/// after, so that a hole lies below the rows at the end of the file and nothing holds what lay in it. Synced.
fn with_a_hole_of(maker: &mut Hold<Process>, hole: u32) {
    let rows = |hold: &mut Hold<Process>, tree: &'static [u8], rows: u32| {
        hold.transact(|db| (0..rows).try_for_each(|key| db.put(tree, &key.to_be_bytes(), &[7; 1800]).map(|_| ())))
            .expect("it is committed")
    };
    rows(maker, b"low", 40);
    rows(maker, b"hole", hole);
    rows(maker, b"tail", 40);
    maker.transact(|db| db.drop_tree(b"hole").map(|_| ())).expect("it is committed");
    for n in 0..2_u8 {
        maker.transact(|db| db.put(b"low", b"after", &[n]).map(|_| ())).expect("it is committed");
    }
    maker.sync().expect("it syncs");
}

/// A hole whose tail, once the rows past it are moved below it, is more than [`GIVES_BACK`] pages, which is what a
/// checkpoint cuts off: a row of 1,800 bytes is a page of its own.
fn with_a_hole(maker: &mut Hold<Process>) {
    with_a_hole_of(maker, 300);
}

/// Checkpoints that wait, each taking a step if one is due, until none is: no more than `most`.
fn finished(hold: &mut Hold<Process>, most: u32, said: &str) {
    for _ in 0..most {
        hold.checkpoint().unwrap_or_else(|failed| panic!("{said}: a checkpoint failed: {failed:?}"));
        hold.catch_up().unwrap_or_else(|failed| panic!("{said}: {failed:?}"));
        if hold.tree().ceiling().is_none() {
            return;
        }
    }
    panic!("{said}: a step is still to be taken after {most} checkpoints");
}

/// A step stopped at `at` as `how` says: whether the checkpoint made that many calls.
fn one(how: Stop, at: u64, seen: &mut BTreeMap<&'static str, u64>) -> bool {
    let said = format!("{how:?}, stopped at call {at}");
    let machine = Machine::new();
    machine.draw_from(at);
    let mut maker = Hold::make(machine.process(), PAGE as u32, WHICH, LEAST, 1).expect("it is made");
    with_a_hole(&mut maker);
    let before = read(&mut maker, &said);
    let long = machine.bytes(Name::Data).expect("there is data").len() as u64 / PAGE;
    let mut beside = match how {
        Stop::DiesBeside => {
            maker.tree().set_moves(MOVES);
            Some(maker)
        }
        Stop::Dies | Stop::Power(_) => {
            let me = maker.system().me();
            drop(maker);
            machine.kill(me);
            let_go(&machine);
            None
        }
    };
    let process = machine.with_turns(Arc::new(Stopping)).process();
    let me = process.me();
    let mut steps = match beside {
        Some(_) => Hold::join(process, WHICH, LEAST, 1).expect("it joins"),
        None => Hold::open(process, WHICH, LEAST).expect("it opens"),
    };
    steps.tree().set_moves(MOVES);
    steps.catch_up().expect("it follows");
    let ceiling = steps.tree().ceiling().unwrap_or_else(|| panic!("{said}: no step is to be taken"));
    let mut done = None;
    let more = stopped(me, at, how, || done = Some(steps.checkpoint()));
    if !more {
        // It ran whole: the step it took is all there is to check, and the loop is over.
        assert!(matches!(done, Some(Ok(Some(_)))), "{said}: {done:?}");
        drop(steps);
        let mut whole = beside.take().unwrap_or_else(|| Hold::open(machine.process(), WHICH, LEAST).expect("it opens"));
        assert_eq!(read(&mut whole, &said), before, "{said}");
        let newest = accounted_for(&machine, &mut whole, &said);
        assert!(newest.reached.iter().all(|page| *page < ceiling), "{said}: something is kept past {ceiling}");
        return false;
    }
    drop(steps);
    let mut goes_on = match how {
        Stop::DiesBeside => {
            let_go(&machine);
            beside.take().expect("it was kept")
        }
        Stop::Dies => {
            let_go(&machine);
            Hold::open(machine.process(), WHICH, LEAST).unwrap_or_else(|failed| panic!("{said}: {failed:?}"))
        }
        Stop::Power(_) => {
            Hold::open(machine.process(), WHICH, LEAST).unwrap_or_else(|failed| panic!("{said}: {failed:?}"))
        }
    };
    goes_on.tree().set_moves(MOVES);
    assert_eq!(read(&mut goes_on, &said), before, "{said}: as it was stopped");
    accounted_for(&machine, &mut goes_on, &said);
    // And the steps after it finish what it began: the file is cut short of where it ended, which only moving the rows
    // at its end gives back.
    finished(&mut goes_on, 40, &said);
    let after = read(&mut goes_on, &said);
    assert_eq!(after, before, "{said}: once the steps are done");
    accounted_for(&machine, &mut goes_on, &said);
    let short = machine.bytes(Name::Data).expect("there is data").len() as u64 / PAGE;
    assert!(short < long, "{said}: the file ends at page {short}, where it ended at {long}");
    *seen
        .entry(match how {
            Stop::Dies => "dies",
            Stop::DiesBeside => "dies beside",
            Stop::Power(_) => "power",
        })
        .or_default() += 1;
    true
}

// holds: space.every-page-accounted
#[test]
fn a_step_stopped_at_any_call_leaves_every_page_one_commit_s_and_the_steps_after_it_finish() {
    let mut seen = BTreeMap::new();
    for how in [Stop::Dies, Stop::DiesBeside, Stop::Power(0), Stop::Power(1)] {
        let mut at = 0;
        while one(how, at, &mut seen) {
            at += 1;
        }
    }
    eprintln!("{seen:?}");
    // A step of a few pages is dozens of calls: each way of stopping reached that many.
    assert!(seen.values().all(|stops| *stops > 20) && seen.len() == 3, "{seen:?}");
}

/// The same commits and checkpoints on a fresh machine, the vacuum's steps no larger than `moves`, and each checkpoint
/// one that waits or not: what the files hold, each by its name, and the newest commit.
fn files_after(moves: u64, waits: bool) -> (BTreeMap<Name, Vec<u8>>, Seq) {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE as u32, WHICH, LEAST, 1).expect("it is made");
    hold.tree().set_moves(moves);
    let mut drawn = hardwood_checks::Drawn::new(7);
    for _ in 0..400 {
        match drawn.below(12) {
            0..=7 => {
                let tree = [b't', b'0' + drawn.below(4) as u8];
                let (from, rows) = (drawn.below(200) as u32, 1 + drawn.below(40) as u32);
                let len = 1 + drawn.below(2000) as usize;
                hold.transact(|db| {
                    (from..from + rows).try_for_each(|key| db.put(&tree, &key.to_be_bytes(), &vec![9; len]).map(|_| ()))
                })
                .expect("it is committed");
            }
            8 => {
                let tree = [b't', b'0' + drawn.below(4) as u8];
                hold.transact(|db| db.drop_tree(&tree).map(|_| ())).expect("it is committed");
            }
            9 => drop(hold.sync().expect("it syncs")),
            _ => {
                let taken = if waits { hold.checkpoint() } else { hold.checkpoint_unless_writing() };
                taken.expect("it is taken");
            }
        }
    }
    hold.catch_up().expect("it follows");
    let newest = hold.tree().seq(At::Newest).expect("it is there");
    let files = machine.names().into_iter().map(|name| (name, machine.bytes(name).expect("it is named"))).collect();
    (files, newest)
}

/// With the vacuum's steps set to move nothing, checkpoints that wait for the writer leave every file byte for byte as
/// checkpoints that do not, which take no step: nothing of the vacuum but its steps changes what is written. With steps
/// to take, the same commits leave more of them, and a shorter file.
#[test]
fn a_vacuum_that_moves_nothing_writes_every_file_as_checkpoints_that_take_no_step() {
    let (none, newest) = files_after(0, true);
    let (unwaited, unwaited_newest) = files_after(8, false);
    assert_eq!(newest, unwaited_newest);
    assert_eq!(none.keys().collect::<Vec<_>>(), unwaited.keys().collect::<Vec<_>>());
    for (name, bytes) in &none {
        assert!(*bytes == unwaited[name], "{name:?} is not as checkpoints that take no step leave it");
    }
    let (stepped, stepped_newest) = files_after(8, true);
    assert!(stepped_newest > newest, "no step was taken: {stepped_newest:?}");
    assert!(stepped != none);
}

/// A database written no more after it has a hole has its tail given back by checkpoints alone: each takes a step, and
/// what the steps leave waiting comes free and is cut off, with nothing written but the steps.
#[test]
fn checkpoints_alone_give_back_the_tail_of_a_database_no_longer_written() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE as u32, WHICH, LEAST, 1).expect("it is made");
    with_a_hole(&mut hold);
    hold.tree().set_moves(MOVES);
    let before = read(&mut hold, "idle");
    let long = machine.bytes(Name::Data).expect("there is data").len() as u64 / PAGE;
    finished(&mut hold, 40, "idle");
    assert_eq!(read(&mut hold, "idle"), before);
    accounted_for(&machine, &mut hold, "idle");
    let short = machine.bytes(Name::Data).expect("there is data").len() as u64 / PAGE;
    assert!(short < long, "the file ends at page {short}, where it ended at {long}");
}

/// The newest commit and the data file's bytes after `rounds` more checkpoints that wait, which find nothing to do and so
/// commit nothing: no step, and no commit to free what a step left, is taken without end.
fn quiet(machine: &Machine, hold: &mut Hold<Process>, rounds: u32, said: &str) {
    hold.catch_up().unwrap_or_else(|failed| panic!("{said}: {failed:?}"));
    let newest = hold.tree().seq(At::Newest).expect("it is there");
    let file = machine.bytes(Name::Data).expect("there is data");
    for round in 0..rounds {
        hold.checkpoint().unwrap_or_else(|failed| panic!("{said}: a checkpoint failed: {failed:?}"));
        hold.catch_up().unwrap_or_else(|failed| panic!("{said}: {failed:?}"));
        assert_eq!(hold.tree().seq(At::Newest).expect("it is there"), newest, "{said}: round {round} committed");
    }
    assert!(machine.bytes(Name::Data).expect("there is data") == file, "{said}: the data file changed");
}

/// Once the tail is given back, checkpoints on a database no longer written commit nothing more.
#[test]
fn checkpoints_on_a_database_given_back_commit_nothing_more() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE as u32, WHICH, LEAST, 1).expect("it is made");
    with_a_hole(&mut hold);
    hold.tree().set_moves(MOVES);
    finished(&mut hold, 40, "idle");
    // What the last step left comes free two checkpoints on, and is cut off then.
    for _ in 0..4 {
        hold.checkpoint().expect("it is taken");
    }
    quiet(&machine, &mut hold, 20, "given back");
}

/// A tail too short to cut off ([`GIVES_BACK`] pages) is not cut, and checkpoints over it go quiet rather than commit
/// without end to free it.
#[test]
fn a_tail_shorter_than_what_is_given_back_is_kept_and_checkpoints_go_quiet() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE as u32, WHICH, LEAST, 1).expect("it is made");
    // A hole of fewer pages than are given back at once: its tail, the rows past it moved below, is shorter still.
    with_a_hole_of(&mut hold, GIVES_BACK as u32 / 2);
    hold.tree().set_moves(MOVES);
    let before = read(&mut hold, "short");
    let long = machine.bytes(Name::Data).expect("there is data").len() as u64 / PAGE;
    finished(&mut hold, 40, "short");
    for _ in 0..4 {
        hold.checkpoint().expect("it is taken");
    }
    quiet(&machine, &mut hold, 20, "short");
    assert_eq!(read(&mut hold, "short"), before);
    accounted_for(&machine, &mut hold, "short");
    let after = machine.bytes(Name::Data).expect("there is data").len() as u64 / PAGE;
    assert_eq!(after, long, "a tail of under {GIVES_BACK} pages was cut");
}

/// A read held by another process from before the steps keeps what it reads, so the tail cannot come free while it is
/// held: checkpoints go quiet rather than commit without end for it, and once it ends they give the tail back.
#[test]
fn a_held_read_does_not_drive_checkpoints_to_commit_and_its_end_lets_the_tail_go() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE as u32, WHICH, LEAST, 1).expect("it is made");
    with_a_hole(&mut hold);
    let before = read(&mut hold, "held");
    let long = machine.bytes(Name::Data).expect("there is data").len() as u64 / PAGE;
    let mut other = Hold::open(machine.process(), WHICH, LEAST).expect("it attaches");
    let reading = other.read().expect("it reads");
    hold.tree().set_moves(MOVES);
    // The steps may still move what lies past the ceiling; what they leave waits on the read.
    for _ in 0..40 {
        hold.checkpoint().expect("it is taken");
    }
    quiet(&machine, &mut hold, 20, "held");
    drop(reading);
    drop(other);
    finished(&mut hold, 40, "held, then let go");
    for _ in 0..4 {
        hold.checkpoint().expect("it is taken");
    }
    assert_eq!(read(&mut hold, "held"), before);
    accounted_for(&machine, &mut hold, "held");
    let short = machine.bytes(Name::Data).expect("there is data").len() as u64 / PAGE;
    assert!(short < long, "the file ends at page {short}, where it ended at {long}");
}
