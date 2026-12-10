//! A process of the simulated machine whose every call is counted by its name, for the checks that hold a cost: what
//! a step asks of the system, and that it does not grow with what it should not.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use hardwood_kernel::system::{Fault, How, Lock, System};
use hardwood_sim::machine::Process;

/// How many times each call was asked, by its name.
pub type Calls = Rc<RefCell<BTreeMap<&'static str, usize>>>;

/// A process of the simulated machine whose every call is counted, by its name.
pub struct Counted {
    process: Process,
    calls: Calls,
}

impl Counted {
    pub fn new(process: Process) -> (Counted, Calls) {
        let calls = Calls::default();
        (Counted { process, calls: calls.clone() }, calls)
    }

    fn ask(&self, call: &'static str) {
        *self.calls.borrow_mut().entry(call).or_default() += 1;
    }
}

/// What was asked since the counts were last cleared, every call with its count, and the counts cleared.
pub fn taken(calls: &Calls) -> Vec<(&'static str, usize)> {
    let taken = calls.borrow().iter().map(|(call, n)| (*call, *n)).collect();
    calls.borrow_mut().clear();
    taken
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
