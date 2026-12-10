//! A write that begins without listing the directory (`docs/track.md`, W4): a writer lists the processes, and asks
//! for their blocks of reader slots, only once the membership word has moved since it last did; and every process
//! that makes a block, or forgets another's own lock file, moves it first.
//!
//! What the system is asked is counted by a system that counts each call and hands it on to the simulated machine's
//! process ([`Counted`]). A call may be made to run something first: a reader of another process starting, at the
//! moment the writer's listing has passed where its block would be.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Error, Hold, Reader};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::readers::{self, SLOTS, Slot};
use hardwood_kernel::system::{Fault, File, How, Lock, Shared, System};
use hardwood_kernel::tree::At;
use hardwood_sim::machine::{Machine, Process};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;
const ALL: (std::ops::Bound<Vec<u8>>, std::ops::Bound<Vec<u8>>) =
    (std::ops::Bound::Unbounded, std::ops::Bound::Unbounded);

type Rows = Vec<(Vec<u8>, Vec<u8>)>;

/// How many times each call was asked, by its name.
type Calls = Rc<RefCell<BTreeMap<&'static str, usize>>>;

/// What runs as a call is asked, before it is handed on: given the call's name, and for `slots` whose and which. A
/// swap of a word of a block of slots runs it too, as `swap` and the block, though it is not a call of the system.
type Before = Rc<RefCell<Option<Box<dyn FnMut(&'static str, u64, u32)>>>>;

/// Run what runs before, taken out while it runs, so that what it runs may ask this system nothing of it.
fn run_before(before: &Before, call: &'static str, of: u64, block: u32) {
    let run = before.borrow_mut().take();
    if let Some(mut run) = run {
        run(call, of, block);
        before.borrow_mut().get_or_insert(run);
    }
}

/// Memory of the simulated machine's, a swap of which runs what runs before.
struct Hooked {
    words: <Process as System>::Shared,
    before: Before,
    /// Which block of slots it is, or none for the lock file's memory.
    block: Option<u32>,
}

impl Shared for Hooked {
    fn words(&self) -> usize {
        self.words.words()
    }
    fn load(&self, word: usize) -> u64 {
        self.words.load(word)
    }
    fn store(&self, word: usize, value: u64) {
        self.words.store(word, value);
    }
    fn swap(&self, word: usize, current: u64, new: u64) -> Result<u64, u64> {
        if let Some(block) = self.block {
            run_before(&self.before, "swap", 0, block);
        }
        self.words.swap(word, current, new)
    }
    fn add(&self, word: usize, more: u64) -> u64 {
        self.words.add(word, more)
    }
}

/// A process of the simulated machine whose every call is counted, may be refused from some call on, and may run
/// something first.
struct Counted {
    process: Process,
    calls: Calls,
    before: Before,
    /// Every call from the first of this name on is refused.
    refused_from: Option<&'static str>,
    refusing: RefCell<bool>,
}

impl Counted {
    fn new(process: Process) -> (Counted, Calls, Before) {
        let (calls, before) = (Calls::default(), Before::default());
        let counted =
            Counted { process, calls: calls.clone(), before: before.clone(), refused_from: None, refusing: false.into() };
        (counted, calls, before)
    }

    fn ask(&self, call: &'static str, of: u64, block: u32) -> Result<(), Fault> {
        *self.calls.borrow_mut().entry(call).or_default() += 1;
        run_before(&self.before, call, of, block);
        if self.refused_from == Some(call) {
            *self.refusing.borrow_mut() = true;
        }
        match *self.refusing.borrow() {
            true => Err(Fault::Io(5)),
            false => Ok(()),
        }
    }
}

impl System for Counted {
    type File = <Process as System>::File;
    type Shared = Hooked;

    fn data(&mut self) -> Result<Self::File, Fault> {
        self.ask("data", 0, 0)?;
        self.process.data()
    }
    fn segments(&self) -> Result<Vec<u64>, Fault> {
        self.ask("segments", 0, 0)?;
        self.process.segments()
    }
    fn segment(&mut self, number: u64, make: bool) -> Result<Option<Self::File>, Fault> {
        self.ask("segment", 0, 0)?;
        self.process.segment(number, make)
    }
    fn delete_segment(&mut self, number: u64) -> Result<(), Fault> {
        self.ask("delete_segment", 0, 0)?;
        self.process.delete_segment(number)
    }
    fn sync_directory(&mut self) -> Result<(), Fault> {
        self.ask("sync_directory", 0, 0)?;
        self.process.sync_directory()
    }
    fn shared(&mut self, words: usize) -> Result<Self::Shared, Fault> {
        self.ask("shared", 0, 0)?;
        let words = self.process.shared(words)?;
        Ok(Hooked { words, before: self.before.clone(), block: None })
    }
    fn slots(&mut self, of: u64, block: u32, words: usize) -> Result<Option<Self::Shared>, Fault> {
        self.ask("slots", of, block)?;
        let words = self.process.slots(of, block, words)?;
        Ok(words.map(|words| Hooked { words, before: self.before.clone(), block: Some(block) }))
    }
    fn me(&self) -> u64 {
        self.process.me()
    }
    fn others(&self) -> Result<Vec<u64>, Fault> {
        self.ask("others", 0, 0)?;
        self.process.others()
    }
    fn forget(&mut self, other: u64) -> Result<(), Fault> {
        self.ask("forget", 0, 0)?;
        self.process.forget(other)
    }
    fn lock(&mut self, which: Lock, how: How, wait: bool) -> Result<bool, Fault> {
        self.ask("lock", 0, 0)?;
        self.process.lock(which, how, wait)
    }
    fn unlock(&mut self, which: Lock) -> Result<(), Fault> {
        self.ask("unlock", 0, 0)?;
        self.process.unlock(which)
    }
    fn wait(&self, word: usize, while_it_holds: u64) -> Result<(), Fault> {
        self.ask("wait", 0, 0)?;
        self.process.wait(word, while_it_holds)
    }
    fn wake(&self, word: usize) -> Result<(), Fault> {
        self.ask("wake", 0, 0)?;
        self.process.wake(word)
    }
    fn now(&self) -> u64 {
        let _ = self.ask("now", 0, 0);
        self.process.now()
    }
}

fn scan(
    db: &mut hardwood_kernel::tree::Db<impl hardwood_kernel::system::File>,
) -> Result<Rows, hardwood_kernel::tree::Error> {
    match db.scan(At::Newest, b"t", &ALL, false, usize::MAX) {
        Err(hardwood_kernel::tree::Error::NoSuchTree) => Ok(Vec::new()),
        rows => rows,
    }
}

/// Commit `n`: every row written again with values of its own, so that each commit stops using the pages of the one
/// before and they are free to be reused once nothing holds it.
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

fn rows_of(n: u8) -> Rows {
    (0..24u8).map(|key| (vec![key], vec![n; 200])).collect()
}

fn asked(calls: &Calls, call: &str) -> usize {
    calls.borrow().get(call).copied().unwrap_or(0)
}

/// The cost W4 closes (`cost.write-begins-without-a-listing`): with another process attached and reading, and
/// nobody attaching or going, a hundred writes list the processes once, at the first, and ask for blocks only then:
/// the other's one, and a second of its that is not there; the writer, which has not read, has none of its own. A
/// write's begin after that asks the system for the writer lock and the time, and nothing else.
#[test]
fn a_hundred_writes_with_nobody_attaching_or_going_list_the_processes_once() {
    let machine = Machine::new();
    let (system, calls, _) = Counted::new(machine.process());
    let mut writer = Hold::make(system, PAGE, WHICH, LEAST, 1).expect("it is made");
    let mut other = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    let mut reader = other.read().expect("it starts");
    calls.borrow_mut().clear();
    for n in 0..100 {
        rewrite(&mut writer, n);
    }
    assert_eq!((asked(&calls, "others"), asked(&calls, "slots")), (1, 2), "listed once, and its blocks asked for then");
    calls.borrow_mut().clear();
    writer.begin().expect("it begins");
    let begun: Vec<(&str, usize)> = calls.borrow().iter().map(|(call, n)| (*call, *n)).collect();
    assert_eq!(begun, [("lock", 1), ("now", 1)], "a begin asks for the writer lock and the time");
    writer.give_up().expect("it is given up");
    // The other's reader held its snapshot throughout, seen through the blocks kept.
    assert_eq!(reader.read(scan), Ok(Vec::new()));
}

/// A process that attaches between two writes: its first reader makes its first block, and adds to the word before
/// it marks a slot. The next write lists again and finds it, and what its reader holds is not reused under it.
#[test]
fn a_process_that_attaches_between_two_writes_is_listed_and_its_reader_s_snapshot_held() {
    let machine = Machine::new();
    let (system, calls, _) = Counted::new(machine.process());
    let mut writer = Hold::make(system, PAGE, WHICH, LEAST, 1).expect("it is made");
    rewrite(&mut writer, 1);
    rewrite(&mut writer, 1);
    let listed = asked(&calls, "others");
    let mut other = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    let mut reader = other.read().expect("it starts");
    for n in 2..40 {
        rewrite(&mut writer, n);
    }
    assert_eq!(asked(&calls, "others"), listed + 1, "listed again once, for its first block");
    assert_eq!(reader.read(scan), Ok(rows_of(1)));
}

/// What `models::membership`'s reduction is about: the writer's listing has passed where another process's next
/// block would be when that process makes it, adds to the word, and a reader of it marks a slot and holds the
/// newest commit. The look in progress misses the block, which is safe, the reader holding no older than the newest;
/// the next write finds the word moved, lists again and finds it; and the reader's snapshot is never reused.
#[test]
fn a_block_made_after_the_writer_s_listing_passed_it_is_found_by_the_next_write() {
    let machine = Machine::new();
    let (system, calls, before) = Counted::new(machine.process());
    let mut writer = Hold::make(system, PAGE, WHICH, LEAST, 1).expect("it is made");
    let first = rewrite(&mut writer, 1);
    let other = Rc::new(RefCell::new(Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out")));
    let whose = other.borrow_mut().system().me();
    // Its first block full, so that its next reader makes a second.
    let full: Vec<Reader<Process>> = (0..SLOTS).map(|_| other.borrow_mut().read().expect("it starts")).collect();
    let late: Rc<RefCell<Option<Reader<Process>>>> = Rc::default();
    {
        let (other, late) = (other.clone(), late.clone());
        *before.borrow_mut() = Some(Box::new(move |call, of, block| {
            // As the writer asks for the block past the other's last, which is not there yet.
            if call == "slots" && of == whose && block == 1 && late.borrow().is_none() {
                *late.borrow_mut() = Some(other.borrow_mut().read().expect("it starts"));
            }
        }));
    }
    let listed = asked(&calls, "others");
    // The word moved for the attach: this write lists, and passes block 1 as it is made.
    rewrite(&mut writer, 2);
    let mut late = late.borrow_mut().take().expect("it started as the listing passed");
    assert_eq!(late.held(), first, "the newest as the look was made");
    drop(full);
    for n in 3..40 {
        rewrite(&mut writer, n);
    }
    assert_eq!(asked(&calls, "others"), listed + 2, "listed for the attach, and again for the block");
    assert_eq!(late.read(scan), Ok(rows_of(1)));
}

/// A process that makes a second block adds to the word before its reader marks a slot in it, whatever the writer
/// does in between: here the first block's readers end, and eight writes run, after the reader has marked its slot
/// and loaded the committed number and before its swap. The first finds the word moved, lists the block and gives
/// the slot its newest; none reuses what the reader comes to hold.
#[test]
fn writes_while_a_reader_starts_in_a_new_block_reuse_nothing_it_holds() {
    let machine = Machine::new();
    let writer = Rc::new(RefCell::new(Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made")));
    rewrite(&mut *writer.borrow_mut(), 1);
    let (system, _, before) = Counted::new(machine.process());
    let mut other = Hold::join(system, WHICH, LEAST, 1).expect("it is laid out");
    let full = Rc::new(RefCell::new((0..SLOTS).map(|_| other.read().expect("it starts")).collect::<Vec<_>>()));
    // The writer lists the other, its one block full.
    rewrite(&mut *writer.borrow_mut(), 2);
    {
        let (writer, full) = (writer.clone(), full.clone());
        let mut ran = false;
        *before.borrow_mut() = Some(Box::new(move |call, _, block| {
            // The reader has marked its slot in the new block and loaded the committed number. Nothing older is held.
            if call == "swap" && block == 1 && !ran {
                ran = true;
                full.borrow_mut().clear();
                for n in 3..11 {
                    rewrite(&mut *writer.borrow_mut(), n);
                }
            }
        }));
    }
    let mut late = other.read().expect("it starts");
    for n in 11..40 {
        rewrite(&mut *writer.borrow_mut(), n);
    }
    assert_eq!(late.read(scan), Ok(rows_of(2)));
}

/// A gone process's file forgotten by an opener moves the word at once, even if that open goes no further: a writer
/// that kept the gone process's blocks lists again, and a kept slot in them holds nothing back from then.
#[test]
fn a_forgotten_process_s_kept_slot_holds_nothing_back_once_it_is_forgotten() {
    let machine = Machine::new();
    let (system, calls, _) = Counted::new(machine.process());
    let mut writer = Hold::make(system, PAGE, WHICH, LEAST, 1).expect("it is made");
    rewrite(&mut writer, 1);
    let mut gone = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    let number = gone.system().me();
    let kept = gone.read_kept().expect("it starts");
    rewrite(&mut writer, 2);
    machine.kill(number);
    for (lock, process) in machine.held_by_the_dead() {
        machine.let_go(lock, process);
    }
    // Its slot still holds, and holds back what it holds.
    for n in 3..20 {
        rewrite(&mut writer, n);
    }
    let held = machine.process().data().expect("it is there").len();
    for n in 20..40 {
        rewrite(&mut writer, n);
    }
    assert!(machine.process().data().expect("it is there").len() > held, "held back while it is kept");
    // An opener forgets it, and is refused everything from then on: its open goes no further.
    let (mut opener, _, _) = Counted::new(machine.process());
    opener.refused_from = Some("unlock");
    assert!(Hold::open(opener, WHICH, LEAST).is_err(), "the open fails after the forget");
    let listed = asked(&calls, "others");
    for n in 40..60 {
        rewrite(&mut writer, n);
    }
    let grown = machine.process().data().expect("it is there").len();
    for n in 60..100 {
        rewrite(&mut writer, n);
    }
    assert_eq!(asked(&calls, "others"), listed + 1, "listed again once");
    assert_eq!(machine.process().data().expect("it is there").len(), grown, "what the gone slot held is used again");
    // A dead process's calls are not made, its ends included.
    std::mem::forget((kept, gone));
}

/// A process that dies is not added for: its file stays, the writer looks at its slots through the blocks it kept,
/// and its reader's snapshot is held until its lease runs out, and no longer.
#[test]
fn a_dead_process_s_reader_is_held_until_its_lease_runs_out_and_no_longer() {
    let machine = Machine::new();
    let (system, calls, _) = Counted::new(machine.process());
    let mut writer = Hold::make(system, PAGE, WHICH, LEAST, 1).expect("it is made");
    writer.set_lease(1_000);
    rewrite(&mut writer, 1);
    let mut dead = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    let number = dead.system().me();
    let reader = dead.read().expect("it starts");
    let held = reader.held();
    rewrite(&mut writer, 2);
    machine.kill(number);
    let listed = asked(&calls, "others");
    let slots = machine.process().slots(number, 0, readers::WORDS).expect("asked").expect("its file is there");
    machine.advance(999);
    rewrite(&mut writer, 3);
    assert_eq!(Slot::read(slots.load(0), held), Slot::Holding(held), "held within its lease");
    machine.advance(1);
    let newest = rewrite(&mut writer, 4);
    assert_eq!(Slot::read(slots.load(0), newest), Slot::Expired, "marked once it has run out");
    assert_eq!(asked(&calls, "others"), listed, "looked at through the blocks kept");
    // A dead process's calls are not made, its ends included.
    std::mem::forget((reader, dead));
}

/// A recovery by the writer's process ends its attachment, and what it kept of the listing with it: its first write
/// after lists again.
#[test]
fn the_first_write_after_a_recovery_lists_again() {
    let machine = Machine::new();
    let (system, calls, _) = Counted::new(machine.process());
    let mut writer = Hold::make(system, PAGE, WHICH, LEAST, 1).expect("it is made");
    let _other = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    rewrite(&mut writer, 1);
    rewrite(&mut writer, 2);
    let listed = asked(&calls, "others");
    writer.lock_file().poison();
    assert_eq!(writer.transact(|db| db.put(b"t", b"k", b"v")).map(|_| ()), Err(Error::Poisoned));
    writer.recover().expect("it recovers");
    rewrite(&mut writer, 3);
    rewrite(&mut writer, 4);
    assert_eq!(asked(&calls, "others"), listed + 1, "listed again once, after the recovery");
}
