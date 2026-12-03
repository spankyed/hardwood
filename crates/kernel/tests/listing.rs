//! A process that stalls between listing the journal's segments and opening them, for as long as another takes to
//! delete every segment it listed.

use std::cell::{Cell, RefCell};

use hardwood_format::journal::Kind;
use hardwood_format::seq::Seq;
use hardwood_kernel::commit::Hold;
use hardwood_kernel::journal::{self, Journal, LEAST};
use hardwood_kernel::system::{Fault, How, Lock, System};
use hardwood_kernel::tree::At;
use hardwood_sim::machine::{Machine, Process};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;

/// A process that stalls after each of its next `stalls` listings of the segments, or once as it has opened `opens`
/// of them, and what goes on meanwhile.
struct Stalling<'m> {
    process: Process,
    stalls: Cell<u32>,
    listings: Cell<u32>,
    opens: Cell<u32>,
    meanwhile: RefCell<Box<dyn FnMut() + 'm>>,
}

impl System for Stalling<'_> {
    type File = <Process as System>::File;
    type Shared = <Process as System>::Shared;

    fn data(&mut self) -> Result<Self::File, Fault> {
        self.process.data()
    }

    fn segments(&self) -> Result<Vec<u64>, Fault> {
        let listed = self.process.segments()?;
        self.listings.set(self.listings.get() + 1);
        if let Some(left) = self.stalls.get().checked_sub(1) {
            self.stalls.set(left);
            (self.meanwhile.borrow_mut())();
        }
        Ok(listed)
    }

    fn segment(&mut self, number: u64, make: bool) -> Result<Option<Self::File>, Fault> {
        let opened = self.process.segment(number, make);
        if let Some(left) = self.opens.get().checked_sub(1) {
            self.opens.set(left);
            if left == 0 {
                (self.meanwhile.borrow_mut())();
            }
        }
        opened
    }

    fn delete_segment(&mut self, number: u64) -> Result<(), Fault> {
        self.process.delete_segment(number)
    }

    fn sync_directory(&mut self) -> Result<(), Fault> {
        self.process.sync_directory()
    }

    fn shared(&mut self, words: usize) -> Result<Self::Shared, Fault> {
        self.process.shared(words)
    }

    fn slots(&mut self, of: u64, block: u32, words: usize) -> Result<Option<Self::Shared>, Fault> {
        self.process.slots(of, block, words)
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

    fn wait(&self, word: usize, while_it_holds: u64) -> Result<(), Fault> {
        self.process.wait(word, while_it_holds)
    }

    fn wake(&self, word: usize) -> Result<(), Fault> {
        self.process.wake(word)
    }

    fn now(&self) -> u64 {
        self.process.now()
    }
}

/// Commits of a segment each, with checkpoints, until every segment there was is deleted.
fn moves_on(writer: &mut Hold<Process>) {
    let newest = *writer.system().segments().expect("listed").last().expect("there is one");
    for n in 0.. {
        assert!(n < 40, "segment {newest} is never deleted");
        writer.transact(|db| db.put(b"t", &[n], &[n; 600 << 10]).map(|_| ())).expect("it is committed");
        writer.checkpoint().expect("it is taken");
        if writer.system().segments().expect("listed").first().is_some_and(|first| *first > newest) {
            return;
        }
    }
}

/// A join stalled so is not refused: it lists the segments again, and what it joins is the database as it now is.
#[test]
fn a_join_stalled_while_every_segment_it_listed_is_deleted_is_not_refused() {
    for stalls in 1..4 {
        let machine = Machine::new();
        let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        moves_on(&mut writer);
        let stalling = Stalling {
            process: machine.process(),
            stalls: Cell::new(stalls),
            listings: Cell::new(0),
            opens: Cell::new(0),
            meanwhile: RefCell::new(Box::new(|| moves_on(&mut writer))),
        };
        let mut joined = Hold::join(stalling, WHICH, LEAST, 1).expect("it is joined");
        joined.catch_up().expect("it follows");
        assert!(joined.tree().get(At::Newest, b"t", &[0]).expect("read").is_some());
        joined.transact(|db| db.put(b"t", b"joined", b"v").map(|_| ())).expect("and writes");
        assert_eq!(joined.system().stalls.get(), 0, "it stalled {stalls} times");
    }
}

/// A process that stalls so at every listing is refused in the end, and does not list for ever.
#[test]
fn a_journal_never_found_where_it_was_listed_is_refused_in_the_end() {
    let machine = Machine::new();
    let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let mut stalling = Stalling {
        process: machine.process(),
        stalls: Cell::new(u32::MAX),
        listings: Cell::new(0),
        opens: Cell::new(0),
        meanwhile: RefCell::new(Box::new(|| moves_on(&mut writer))),
    };
    let found = Journal::open(&mut stalling, WHICH, LEAST).err();
    assert!(matches!(found, Some(journal::Error::Missing(_))), "{found:?}");
    assert!((2..=16).contains(&stalling.listings.get()), "{} listings", stalling.listings.get());
}

/// A trim between the opening of two segments, of those after the first opened and not of the last: the journal
/// begins after the last one gone, and what was opened before is not taken for its head. It is read from there
/// through to what is published.
#[test]
fn what_was_opened_before_a_segment_found_gone_is_not_the_journal_s_head() {
    for opens in 1..4 {
        let machine = Machine::new();
        let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        for n in 0..6u8 {
            writer.transact(|db| db.put(b"t", &[n], &[n; 600 << 10]).map(|_| ())).expect("it is committed");
        }
        let listed = machine.process().segments().expect("listed");
        let last = writer.lock_file().committed();
        // Two checkpoints, the second of which trims to the first's: the segments of the six but the last.
        let trims = || {
            writer.checkpoint().expect("it is taken");
            writer.transact(|db| db.put(b"u", b"k", b"v").map(|_| ())).expect("it is committed");
            writer.checkpoint().expect("it is taken");
        };
        let mut stalling = Stalling {
            process: machine.process(),
            stalls: Cell::new(0),
            listings: Cell::new(0),
            opens: Cell::new(opens),
            meanwhile: RefCell::new(Box::new(trims)),
        };
        let mut journal = Journal::open(&mut stalling, WHICH, LEAST).expect("it is found");
        assert_eq!(stalling.opens.get(), 0, "it stalled");
        let kept = machine.process().segments().expect("listed");
        assert!(
            listed.len() >= 5 && kept[0] > listed[opens as usize] && listed.contains(&kept[0]),
            "{listed:?} {kept:?}"
        );
        let mut reading = journal.read();
        let mut read = Seq::NONE;
        while let Some((_, record)) = reading.next(&mut stalling).expect("it is read") {
            if let Kind::Commit { seq, .. } = record.kind {
                read = read.max(seq);
            }
        }
        assert!(read >= last, "after {opens} opened, read to {read:?} of {last:?}");
    }
}
