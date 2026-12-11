//! A reader's slot and the writer's look at it, with another process's step made at a chosen call between two of
//! theirs: what the swaps are for, and what the leases are timed from (`kernel::readers`).
//!
//! The words are a simulated machine's, reached through a wrapper that runs what the check chooses at its nth call
//! of a kind.

use std::cell::RefCell;
use std::rc::Rc;

use hardwood_format::seq::Seq;
use hardwood_kernel::readers::{self, SLOTS, Slot, Started, WORDS};
use hardwood_kernel::system::{Fault, How, Lock, Shared, System};
use hardwood_sim::machine::{Machine, Process, Words};

/// The calls a wrapper is told of, before each is made.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Call {
    Load,
    Store,
    Swap,
}

type Hook = Rc<RefCell<dyn FnMut(Call, &Words)>>;

/// Words, and what goes on at their calls.
struct Hooking {
    inner: Words,
    hook: Hook,
}

impl Hooking {
    fn at(&self, call: Call) {
        (self.hook.borrow_mut())(call, &self.inner);
    }
}

impl Shared for Hooking {
    fn words(&self) -> usize {
        self.inner.words()
    }

    fn load(&self, word: usize) -> u64 {
        self.at(Call::Load);
        self.inner.load(word)
    }

    fn store(&self, word: usize, value: u64) {
        self.at(Call::Store);
        self.inner.store(word, value);
    }

    fn swap(&self, word: usize, current: u64, new: u64) -> Result<u64, u64> {
        self.at(Call::Swap);
        self.inner.swap(word, current, new)
    }

    fn add(&self, word: usize, more: u64) -> u64 {
        self.inner.add(word, more)
    }
}

/// A process whose reader slots are [`Hooking`].
struct Looking {
    process: Process,
    hook: Hook,
}

impl System for Looking {
    type File = <Process as System>::File;
    type Shared = Hooking;

    fn data(&mut self) -> Result<Self::File, Fault> {
        self.process.data()
    }

    fn segments(&self) -> Result<Vec<u64>, Fault> {
        self.process.segments()
    }

    fn segment(&mut self, number: u64, make: bool) -> Result<Option<Self::File>, Fault> {
        self.process.segment(number, make)
    }

    fn delete_segment(&mut self, number: u64) -> Result<(), Fault> {
        self.process.delete_segment(number)
    }

    fn sync_directory(&mut self) -> Result<(), Fault> {
        self.process.sync_directory()
    }

    fn shared(&mut self, words: usize) -> Result<Self::Shared, Fault> {
        let inner = self.process.shared(words)?;
        Ok(Hooking { inner, hook: Rc::clone(&self.hook) })
    }

    fn slots(&mut self, of: u64, block: u32, words: usize) -> Result<Option<Self::Shared>, Fault> {
        let inner = self.process.slots(of, block, words)?;
        Ok(inner.map(|inner| Hooking { inner, hook: Rc::clone(&self.hook) }))
    }

    fn me(&self) -> u64 {
        self.process.me()
    }

    fn others(&self) -> Result<Vec<u64>, Fault> {
        self.process.others()
    }

    fn forget(&mut self, other: u64) -> Result<(), Fault> {
        self.process.forget(other)
    }

    fn lock(&mut self, which: Lock, how: How, wait: bool) -> Result<bool, Fault> {
        self.process.lock(which, how, wait)
    }

    fn unlock(&mut self, which: Lock) -> Result<(), Fault> {
        self.process.unlock(which)
    }

    fn wait(&self, word: usize, while_it_holds: u64, at_most: u64) -> Result<(), Fault> {
        self.process.wait(word, while_it_holds, at_most)
    }

    fn wake(&self, word: usize) -> Result<(), Fault> {
        self.process.wake(word)
    }

    fn now(&self) -> u64 {
        self.process.now()
    }
}

const LEASE: u64 = 100;

/// A reader's process with its block of slots, and a writer's whose calls run `hook`.
fn pair(hook: impl FnMut(Call, &Words) + 'static) -> (Process, Words, Looking) {
    let machine = Machine::new();
    let mut reader = machine.process();
    reader.lock(Lock::Own, How::Exclusive, true).expect("its own lock");
    let slots = reader.slots(reader.me(), 0, WORDS).expect("asked").expect("made");
    let mut writer = machine.process();
    writer.lock(Lock::Own, How::Exclusive, true).expect("its own lock");
    let hook: Hook = Rc::new(RefCell::new(hook));
    (reader, slots, Looking { process: writer, hook })
}

fn look(looking: &mut Looking, newest: Seq, now: u64) -> Option<Seq> {
    readers::look(looking, 0, newest, now, LEASE).expect("the readers are looked at")
}

/// A writer that finds the mark of a starting reader gives it the newest commit by a swap: a reader whose own swap
/// comes between the writer's load and its swap holds the snapshot it loaded, and is not overwritten.
#[test]
fn a_reader_that_takes_its_snapshot_as_the_writer_gives_keeps_it() {
    let (loaded, newest) = (Seq::new(1, 4), Seq::new(1, 9));
    let taken = Rc::new(RefCell::new(false));
    let seen = Rc::clone(&taken);
    let mut calls = 0;
    let (_, slots, mut writer) = pair(move |_, words| {
        // Between the writer's load of the slot and whatever it does next, the reader's swap.
        calls += 1;
        if calls == 2 {
            *seen.borrow_mut() = true;
            words.swap(0, Slot::Pending.word(), Slot::Holding(loaded).word()).expect("it was pending");
        }
    });
    slots.store(1, 0);
    slots.store(0, Slot::Pending.word());
    let held = look(&mut writer, newest, 0);
    assert!(*taken.borrow());
    assert_eq!(Slot::read(slots.load(0), newest), Slot::Holding(loaded), "the reader holds what it took");
    assert!(held.is_none_or(|held| held <= loaded), "what is held is no newer than what it took: {held:?}");
}

/// A writer marks an expired holder by a swap of what it read: a reader that ends and begins again in between holds
/// the newest commit in a slot the writer's mark would be of another reader's.
#[test]
fn a_reader_that_begins_again_as_the_writer_marks_is_not_marked() {
    let (old, newest) = (Seq::new(1, 2), Seq::new(1, 9));
    let done = Rc::new(RefCell::new(0));
    let seen = Rc::clone(&done);
    let (_, slots, mut writer) = pair(move |call, words| {
        // Between the writer's loads and its mark, the reader has ended and begun again, at the newest commit.
        if matches!(call, Call::Swap | Call::Store) && *seen.borrow() == 0 {
            *seen.borrow_mut() = 1;
            words.store(0, Slot::Holding(newest).word());
            words.store(1, 1_000);
        }
    });
    slots.store(0, Slot::Holding(old).word());
    slots.store(1, 0);
    let _ = look(&mut writer, newest, 1_000);
    assert_eq!(Slot::read(slots.load(0), newest), Slot::Holding(newest), "what the reader holds now is not marked");
}

/// A reader that was given the newest commit and is marked expired between reading that and taking it begins again,
/// and does not read the snapshot it was given.
#[test]
fn a_reader_marked_expired_as_it_takes_what_it_was_given_begins_again() {
    let given = Seq::new(1, 9);
    let machine = Machine::new();
    let mut reader = machine.process();
    reader.lock(Lock::Own, How::Exclusive, true).expect("its own lock");
    let slots = reader.slots(reader.me(), 0, WORDS).expect("asked").expect("made");
    let stores = Rc::new(RefCell::new(0));
    let seen = Rc::clone(&stores);
    let hook: Hook = Rc::new(RefCell::new(move |call, words: &Words| {
        // The second store in a start is of when it takes what it was given: the writer marks it there.
        if call == Call::Store {
            let mut stores = seen.borrow_mut();
            *stores += 1;
            if *stores == 3 {
                words.swap(0, Slot::Given(given).word(), Slot::Expired.word()).expect("it was given");
            }
        }
    }));
    let hooked = Hooking { inner: reader.slots(reader.me(), 0, WORDS).expect("asked").expect("made"), hook };
    let began_again = readers::start(&hooked, 0, 7, || {
        // The writer gives the starting reader the newest, between its mark and its own swap.
        let _ = slots.swap(0, Slot::Pending.word(), Slot::Given(given).word());
        Seq::new(1, 3)
    });
    assert_eq!(began_again, Started::Again);
}

/// A given slot's lease is from the giving, not from its reader's mark, and one whose lease has run out is marked
/// even when no commit came between.
#[test]
fn the_lease_of_a_given_slot_is_from_the_giving() {
    let newest = Seq::new(1, 9);
    let (_, slots, mut writer) = pair(|_, _| {});
    // Marked at time 5 by its reader, and given at 60.
    slots.store(1, 5);
    slots.store(0, Slot::Pending.word());
    look(&mut writer, newest, 60);
    assert_eq!(Slot::read(slots.load(0), newest), Slot::Given(newest));
    assert_eq!(slots.load(1), 60, "its lease is from when it was given");
    // A lease's length from its mark, and not yet from the giving: it is as it was.
    look(&mut writer, newest, 5 + LEASE);
    assert_eq!(Slot::read(slots.load(0), newest), Slot::Given(newest), "not yet a lease since it was given");
    // A lease from the giving, the newest commit unchanged: marked.
    look(&mut writer, newest, 60 + LEASE);
    assert_eq!(Slot::read(slots.load(0), newest), Slot::Expired, "a lease after it was given");
}

/// A reader that takes what it was given times its lease from its take.
#[test]
fn a_reader_s_lease_is_from_its_take_of_what_it_was_given() {
    let given = Seq::new(1, 9);
    let machine = Machine::new();
    let mut reader = machine.process();
    reader.lock(Lock::Own, How::Exclusive, true).expect("its own lock");
    let slots = reader.slots(reader.me(), 0, WORDS).expect("asked").expect("made");
    let started = readers::start(&slots, 0, 40, || {
        // The writer gives it, and notes that it gave it at 10: what it took is at 40.
        slots.store(1, 10);
        let _ = slots.swap(0, Slot::Pending.word(), Slot::Given(given).word());
        Seq::new(1, 3)
    });
    assert_eq!(started, Started::Holding(given));
    assert_eq!(slots.load(1), 40, "the lease began at the take");
}

/// Every slot of a block is another reader's, whatever its place.
#[test]
fn each_slot_of_a_block_is_looked_at() {
    let newest = Seq::new(1, 9);
    for at in [0, 1, SLOTS / 2, SLOTS - 1] {
        let (_, slots, mut writer) = pair(|_, _| {});
        slots.store(2 * at, Slot::Holding(Seq::new(1, 2)).word());
        slots.store(2 * at + 1, 0);
        assert_eq!(look(&mut writer, newest, 1), Some(Seq::new(1, 2)), "slot {at}");
    }
}
