//! What beginning a write asks of the system (`cost.write-begins-without-a-listing`, W4): a writer lists the processes,
//! and asks for their blocks of reader slots, only once the membership word has moved since it last did, which a
//! process attaching (its first block) or going (its file forgotten) moves. Otherwise a begin asks for the writer lock
//! and the time, and nothing that grows with the files in the directory or the journal's segments.
//!
//! Every call a process makes of the simulated machine is counted by its name ([`Counted`]).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use hardwood_format::seq::Seq;
use hardwood_kernel::commit::Hold;
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::{Fault, How, Lock, System};
use hardwood_sim::machine::{Machine, Process};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;

/// How many times each call was asked, by its name.
type Calls = Rc<RefCell<BTreeMap<&'static str, usize>>>;

/// A process of the simulated machine whose every call is counted, by its name.
struct Counted {
    process: Process,
    calls: Calls,
}

impl Counted {
    fn new(process: Process) -> (Counted, Calls) {
        let calls = Calls::default();
        (Counted { process, calls: calls.clone() }, calls)
    }

    fn ask(&self, call: &'static str) {
        *self.calls.borrow_mut().entry(call).or_default() += 1;
    }
}

impl System for Counted {
    type File = <Process as System>::File;
    type Shared = <Process as System>::Shared;

    fn data(&mut self) -> Result<Self::File, Fault> {
        self.ask("data");
        self.process.data()
    }
    fn segments(&self) -> Result<Vec<u64>, Fault> {
        self.ask("segments");
        self.process.segments()
    }
    fn segment(&mut self, number: u64, make: bool) -> Result<Option<Self::File>, Fault> {
        self.ask("segment");
        self.process.segment(number, make)
    }
    fn delete_segment(&mut self, number: u64) -> Result<(), Fault> {
        self.ask("delete_segment");
        self.process.delete_segment(number)
    }
    fn sync_directory(&mut self) -> Result<(), Fault> {
        self.ask("sync_directory");
        self.process.sync_directory()
    }
    fn shared(&mut self, words: usize) -> Result<Self::Shared, Fault> {
        self.ask("shared");
        self.process.shared(words)
    }
    fn slots(&mut self, of: u64, block: u32, words: usize) -> Result<Option<Self::Shared>, Fault> {
        self.ask("slots");
        self.process.slots(of, block, words)
    }
    fn me(&self) -> u64 {
        self.process.me()
    }
    fn others(&self) -> Result<Vec<u64>, Fault> {
        self.ask("others");
        self.process.others()
    }
    fn forget(&mut self, other: u64) -> Result<(), Fault> {
        self.ask("forget");
        self.process.forget(other)
    }
    fn lock(&mut self, which: Lock, how: How, wait: bool) -> Result<bool, Fault> {
        self.ask("lock");
        self.process.lock(which, how, wait)
    }
    fn unlock(&mut self, which: Lock) -> Result<(), Fault> {
        self.ask("unlock");
        self.process.unlock(which)
    }
    fn wait(&self, word: usize, while_it_holds: u64, at_most: u64) -> Result<(), Fault> {
        self.ask("wait");
        self.process.wait(word, while_it_holds, at_most)
    }
    fn wake(&self, word: usize) -> Result<(), Fault> {
        self.ask("wake");
        self.process.wake(word)
    }
    fn now(&self) -> u64 {
        self.ask("now");
        self.process.now()
    }
}

/// Commit `n`: every row written again, so that each commit stops using the pages of the one before.
fn rewrite<S: System>(hold: &mut Hold<S>, n: u8) -> Seq {
    let (seq, ()) = hold
        .transact(|db| {
            for key in 0..24u8 {
                db.put(b"t", &[key], &[n; 200])?;
            }
            Ok(())
        })
        .expect("it is committed");
    seq
}

fn asked(calls: &Calls, call: &str) -> usize {
    calls.borrow().get(call).copied().unwrap_or(0)
}

/// What one begin asks of the system, by call.
fn a_begin<S: System>(hold: &mut Hold<S>, calls: &Calls) -> Vec<(&'static str, usize)> {
    calls.borrow_mut().clear();
    hold.begin().expect("it begins");
    let begun = calls.borrow().iter().map(|(call, n)| (*call, *n)).collect();
    hold.give_up().expect("it is given up");
    begun
}

/// With another process attached and reading, and nobody attaching or going, a hundred writes list the processes
/// once, at the first, and ask for blocks only then: the other's one, and a second of its that is not there. A
/// begin after that asks for the writer lock and the time, and nothing else.
// holds: cost.write-begins-without-a-listing
#[test]
fn a_hundred_writes_with_nobody_attaching_or_going_list_the_processes_once() {
    let machine = Machine::new();
    let (system, calls) = Counted::new(machine.process());
    let mut writer = Hold::make(system, PAGE, WHICH, LEAST, 1).expect("it is made");
    let mut other = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    let reader = other.read().expect("it starts");
    calls.borrow_mut().clear();
    for n in 0..100 {
        rewrite(&mut writer, n);
    }
    assert_eq!((asked(&calls, "others"), asked(&calls, "slots")), (1, 2), "listed once, and its blocks asked for then");
    assert_eq!(
        a_begin(&mut writer, &calls),
        [("lock", 1), ("now", 1)],
        "a begin asks for the writer lock and the time"
    );
    drop(reader);
}

/// A process that goes, and is forgotten by the next to open, moves the word: the writer's next write lists once
/// more, and no write after it lists again while nobody else attaches or goes.
// holds: cost.write-begins-without-a-listing
#[test]
fn a_process_forgotten_has_the_next_write_list_once_and_no_more() {
    let machine = Machine::new();
    let (system, calls) = Counted::new(machine.process());
    let mut writer = Hold::make(system, PAGE, WHICH, LEAST, 1).expect("it is made");
    let mut gone = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    let reader = gone.read().expect("it starts");
    for n in 0..10 {
        rewrite(&mut writer, n);
    }
    let listed = asked(&calls, "others");
    // It goes as a process does, its locks let go with it; the next to open finds its lock free and forgets it.
    let me = gone.system().me();
    drop(reader);
    drop(gone);
    machine.kill(me);
    for (lock, of) in machine.held_by_the_dead() {
        machine.let_go(lock, of);
    }
    let opener = Hold::open(machine.process(), WHICH, LEAST).expect("it joins");
    for n in 10..60 {
        rewrite(&mut writer, n);
    }
    assert_eq!(asked(&calls, "others"), listed + 1, "listed once for the process forgotten, and no more");
    assert_eq!(a_begin(&mut writer, &calls), [("lock", 1), ("now", 1)]);
    drop(opener);
}

/// What a begin asks does not grow with the directory or the journal: the same two calls with one other process
/// attached and the journal one segment long, and with twenty others attached, each with a reader, and the journal
/// grown.
#[test]
fn a_begin_asks_the_same_however_many_processes_and_segments_there_are() {
    let machine = Machine::new();
    let (system, calls) = Counted::new(machine.process());
    let mut writer = Hold::make(system, PAGE, WHICH, LEAST, 1).expect("it is made");
    rewrite(&mut writer, 0);
    let (few, segments) =
        (machine.process().others().expect("listed").len(), machine.process().segments().expect("listed").len());
    let first = a_begin(&mut writer, &calls);
    let mut others = Vec::new();
    for _ in 0..20 {
        let mut other = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
        let reader = other.read().expect("it starts");
        others.push((other, reader));
    }
    for n in 1..200 {
        rewrite(&mut writer, n);
    }
    // Records past a segment's room, so that the journal rolls on to more.
    for n in 0..12u8 {
        writer.transact(|db| db.put(b"large", &[n], &vec![n; 300 << 10])).expect("it is committed");
    }
    let (many, grown) =
        (machine.process().others().expect("listed").len(), machine.process().segments().expect("listed").len());
    assert!(many >= few + 20, "the directory grew: {few} others, then {many}");
    assert!(grown > segments, "the journal grew: {segments} segments, then {grown}");
    let last = a_begin(&mut writer, &calls);
    assert_eq!((first.as_slice(), last.as_slice()), (&[("lock", 1), ("now", 1)][..], &[("lock", 1), ("now", 1)][..]));
    drop(others);
}
