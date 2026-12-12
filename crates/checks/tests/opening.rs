//! Opening, held by what an open does to the machine, whatever it says of itself: what it syncs and writes, and
//! whether it recovers, which is whether it stores into the lock file's words, since an open that joins stores
//! nothing there.

use crate::watched;

use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use hardwood_checks::Drawn;
use hardwood_kernel::commit::Hold;
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::{File as _, How, Lock, System as _};
use hardwood_sim::machine::{Machine, Process};
use hardwood_sim::schedule::{self, Deaths, Ended, Part};
use watched::{Call, Watched, Watcher};

const WHICH: [u8; 16] = *b"opened in order!";
const PAGE: u32 = 4096;

/// How many of each call were made.
#[derive(Default, Clone, Copy, Debug)]
struct Made {
    writes: u64,
    syncs: u64,
}

#[derive(Default)]
struct Counting(Mutex<Made>);

impl Counting {
    fn taken(&self) -> Made {
        std::mem::take(&mut *self.0.lock().expect("held"))
    }
}

impl Watcher for Counting {
    fn before(&self, call: Call) {
        let mut made = self.0.lock().expect("held");
        match call {
            Call::Write | Call::Grow | Call::Punch | Call::Cut => made.writes += 1,
            Call::Sync | Call::SyncDirectory => made.syncs += 1,
            _ => {}
        }
    }
}

fn put(hold: &mut Hold<Watched<Process>>, n: u64, len: usize) {
    hold.transact(|db| db.put(b"t", &n.to_be_bytes(), &vec![n as u8; len])).expect("it is committed");
}

/// Databases left in every way a run leaves them, and then opened: by a process that joins, by one after every
/// process died, and by one after the power was lost. None of them syncs anything. Where every commit is of the
/// checkpoint, there is nothing to replay, and nothing is written; so is nothing by a process that joins.
// holds: open.syncs-nothing
/// A watched file's punch and cut are told as changes to it and made of the file inside: the cut shortens it, where a
/// file that did not pass it on would refuse.
#[test]
fn a_punch_and_a_cut_of_a_watched_file_are_told_and_made() {
    let machine = Machine::new();
    let by = Rc::new(Counting::default());
    let mut process = Watched { inner: machine.process(), by: Rc::clone(&by) as Rc<dyn Watcher> };
    let mut data = process.data().expect("made");
    data.grow(8192).expect("grown");
    data.write(0, &[7; 8192]).expect("written");
    by.taken();
    data.punch(0, 4096).expect("punched");
    data.cut(4096).expect("cut");
    assert_eq!(by.taken().writes, 2);
    assert_eq!(machine.bytes(hardwood_sim::machine::Name::Data), Some(vec![0; 4096]));
}

#[test]
fn an_open_syncs_nothing_and_with_nothing_to_replay_it_writes_nothing() {
    let (mut replayed, mut whole, mut joined, mut wrote) = (0, 0, 0, 0);
    for seed in 0..60 {
        let mut drawn = Drawn::new(seed);
        let machine = Machine::new();
        machine.draw_from(seed);
        let by = Rc::new(Counting::default());
        let process = |machine: &Machine| Watched { inner: machine.process(), by: Rc::clone(&by) as Rc<dyn Watcher> };
        let mut hold = Hold::make(process(&machine), PAGE, WHICH, LEAST, 1).expect("it is made");
        let mut n = 0;
        for round in 0..8 {
            let at = format!("seed {seed}, round {round}");
            for _ in 0..drawn.below(12) {
                n += 1;
                // Now and then more than a segment holds, over a few commits.
                let len = if drawn.once_in(5) { 200 << 10 } else { 40 };
                put(&mut hold, n, len);
                if drawn.once_in(4) {
                    hold.sync().expect("it is synced");
                }
            }
            // Whether every commit made is of the checkpoint.
            let last = drawn.once_in(2);
            if last {
                hold.checkpoint().expect("a checkpoint is taken");
            }
            // One that joins.
            let _ = by.taken();
            let other = Hold::open(process(&machine), WHICH, LEAST).expect("it joins");
            let made = by.taken();
            assert_eq!((made.syncs, made.writes), (0, 0), "{at}: an open that joined");
            joined += 1;
            drop(other);
            let power = drawn.once_in(2);
            if power {
                drop(hold);
                machine.restart(drawn.number());
            } else {
                let me = hold.system().me();
                drop(hold);
                machine.kill(me);
            }
            // Those that joined are gone too.
            for number in machine.process().others().expect("they are listed") {
                machine.kill(number);
            }
            for (lock, of) in machine.held_by_the_dead() {
                machine.let_go(lock, of);
            }
            let _ = by.taken();
            hold = Hold::open(process(&machine), WHICH, LEAST).expect("it opens");
            let made = by.taken();
            assert_eq!(made.syncs, 0, "{at}: an open that recovered synced");
            if last {
                assert_eq!(made.writes, 0, "{at}: an open with nothing to replay wrote");
                whole += 1;
            } else {
                replayed += 1;
                wrote += usize::from(made.writes > 0);
            }
        }
    }
    assert!(joined > 400 && replayed > 100 && whole > 100, "{joined} {replayed} {whole}");
    // What the check is of: an open with something to replay does write, so a write would have been seen.
    assert!(wrote > 50, "{wrote} of {replayed} wrote");
}

/// What each process of a run is seen to do.
#[derive(Default)]
struct Seen {
    /// Those that have the database open: each from when it lets the recovery lock go to when it lets go.
    open: BTreeSet<u64>,
    /// The one that is recovering, from the first word it stores.
    recovering: Option<u64>,
    /// Whether a recovery has finished since the machine started.
    finished: bool,
    recoveries: u64,
    joins: u64,
    wrong: Option<String>,
}

/// One process's part in an open, told to what it shares with the others.
struct Opening {
    machine: Machine,
    me: u64,
    seen: Arc<Mutex<Seen>>,
    /// Whether it is opening, and whether it has stored a word of the lock file as it does.
    at: Mutex<(bool, bool)>,
}

impl Opening {
    fn closed(&self) {
        self.seen.lock().expect("held").open.remove(&self.me);
    }
}

impl Watcher for Opening {
    fn after(&self, call: Call) {
        let mut at = self.at.lock().expect("held");
        if !at.0 || !self.machine.is_alive(self.me) {
            return;
        }
        let mut seen = self.seen.lock().expect("held");
        let machine = self.machine.clone();
        match call {
            Call::Store(_) | Call::Swap(_) if !at.1 => {
                // A recovery begins: nobody has it open, and nobody else recovers. Its first word set is a store or
                // a swap; an add is a count bumped, as an opener does when it forgets a gone process, and is not one.
                at.1 = true;
                let (me, others) = (self.me, &seen.open);
                let there: Vec<u64> = others.iter().copied().filter(|other| machine.is_alive(*other)).collect();
                if !there.is_empty() {
                    seen.wrong = Some(format!("process {me} recovers while {there:?} have it open"));
                }
                if let Some(other) = seen.recovering.filter(|other| machine.is_alive(*other)) {
                    seen.wrong = Some(format!("process {me} recovers while {other} does"));
                }
                (seen.recovering, seen.finished) = (Some(me), false);
                seen.recoveries += 1;
            }
            // It has taken its own lock, which it does once it has recovered: a process that dies from here on is
            // one another may find there for a while, and join after.
            Call::Lock(Lock::Own, How::Exclusive) if at.1 => (seen.recovering, seen.finished) = (None, true),
            Call::Unlock(Lock::Recovery) => {
                // It has the database open: a recovery finished, its own or another's.
                at.0 = false;
                if !at.1 {
                    seen.joins += 1;
                    if !seen.finished {
                        seen.wrong = Some(format!("process {} joined what no recovery had finished", self.me));
                    }
                }
                seen.open.insert(self.me);
            }
            _ => {}
        }
    }
}

/// Processes that open, commit, close, and die at any call, all in an order drawn from a seed, and then the power
/// lost and more of them: a recovery runs only while nobody has the database open, one at a time, and nobody joins
/// but after one that finished since the machine last started.
// holds: open.recovers-or-joins
#[test]
fn a_process_recovers_only_where_nobody_is_there_and_joins_only_what_was_recovered() {
    let (mut recoveries, mut joins, mut died, mut opened) = (0, 0, 0, 0);
    for seed in 0..150 {
        let mut drawn = Drawn::new(seed);
        let machine = Machine::new();
        drop(Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made"));
        machine.restart(seed);
        let seen = Arc::new(Mutex::new(Seen::default()));
        for round in 0..4 {
            let at = format!("seed {seed}, round {round}");
            let parts: Vec<Part> = (0..5)
                .map(|_| {
                    let seen = Arc::clone(&seen);
                    let mut draws = Drawn::new(drawn.number());
                    Box::new(move |process: &mut Process| {
                        let (me, machine) = (process.me(), process.machine().clone());
                        // It starts late or early.
                        for _ in 0..draws.below(40) {
                            let _ = process.segments();
                        }
                        let by = Rc::new(Opening { machine: machine.clone(), me, seen, at: Mutex::new((true, false)) });
                        let watched = Watched { inner: process, by: Rc::clone(&by) as Rc<dyn Watcher> };
                        let mut hold = Hold::open(watched, WHICH, LEAST).expect("it opens");
                        for _ in 0..draws.below(4) {
                            hold.transact(|db| db.put(b"t", &me.to_be_bytes(), b"v")).expect("it is committed");
                        }
                        // It closes: it says so first, and its locks go as a process's do.
                        by.closed();
                        drop(hold);
                        machine.kill(me);
                    }) as Part
                })
                .collect();
            let deaths = Deaths::OneIn { one_in: 250, most: 3 };
            let outcome = schedule::run(&machine, drawn.number(), deaths, parts);
            let mut seen = seen.lock().expect("held");
            if let Some(wrong) = seen.wrong.take() {
                panic!("{at}: {wrong}");
            }
            assert_eq!(outcome.finding, None, "{at}");
            died += outcome.ended.values().filter(|ended| matches!(ended, Ended::Died(_))).count();
            opened += outcome.ended.values().filter(|ended| matches!(ended, Ended::Finished)).count();
            // The next round is of the machine as this one left it, with nobody there, or started again.
            seen.open.clear();
            seen.recovering = None;
            if drawn.once_in(2) {
                machine.restart(drawn.number());
                seen.finished = false;
            }
            recoveries += std::mem::take(&mut seen.recoveries);
            joins += std::mem::take(&mut seen.joins);
        }
    }
    assert!(recoveries > 500 && joins > 500 && died > 300 && opened > 1_000, "{recoveries} {joins} {died} {opened}");
}
