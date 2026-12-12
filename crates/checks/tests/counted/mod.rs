//! A process of the simulated machine whose every call is counted, for the checks that hold a cost: what a step asks
//! of the system, and that it does not grow with what it should not. Each call is counted by its name; and each call
//! that is of a file, by what it does and the file it is of (`sync segment 3`, `write data`), apart, so that a check
//! of the names alone does not see the reads and writes of the files.
#![allow(dead_code, reason = "each check that includes it uses the part it counts by")]

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::rc::Rc;

use hardwood_kernel::system::{Fault, File, How, Lock, System};
use hardwood_sim::machine::Process;

/// How many times each call was asked, by its name.
pub type Calls = Rc<RefCell<BTreeMap<&'static str, usize>>>;

/// How many times each call of a file, or of the directory's entries, was asked: by what it does and what it is of.
pub type Of = Rc<RefCell<BTreeMap<String, u64>>>;

/// A process of the simulated machine whose every call is counted.
pub struct Counted {
    process: Process,
    calls: Calls,
    of: Of,
}

impl Counted {
    pub fn new(process: Process) -> (Counted, Calls) {
        let (counted, calls, _) = Counted::by_file(process);
        (counted, calls)
    }

    /// The same, with the counts of the calls of each file.
    pub fn by_file(process: Process) -> (Counted, Calls, Of) {
        let (calls, of) = (Calls::default(), Of::default());
        (Counted { process, calls: calls.clone(), of: of.clone() }, calls, of)
    }

    fn ask(&self, call: &'static str) {
        *self.calls.borrow_mut().entry(call).or_default() += 1;
    }

    fn of(&self, file: <Process as System>::File, name: String) -> Counting {
        Counting { file, name, of: Rc::clone(&self.of) }
    }
}

/// What was asked since the counts were last cleared, every call with its count, and the counts cleared.
pub fn taken(calls: &Calls) -> Vec<(&'static str, usize)> {
    let taken = calls.borrow().iter().map(|(call, n)| (*call, *n)).collect();
    calls.borrow_mut().clear();
    taken
}

fn ask_of(of: &Of, call: String) {
    *of.borrow_mut().entry(call).or_default() += 1;
}

/// A file of a counted process: the data file, or a segment by its number.
pub struct Counting {
    file: <Process as System>::File,
    name: String,
    of: Of,
}

impl File for Counting {
    fn len(&self) -> u64 {
        ask_of(&self.of, format!("len {}", self.name));
        self.file.len()
    }
    fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
        ask_of(&self.of, format!("read {}", self.name));
        self.file.copy_out(at, into)
    }
    fn compare(&self, at: u64, len: usize, with: &[u8]) -> Result<Ordering, Fault> {
        ask_of(&self.of, format!("read {}", self.name));
        self.file.compare(at, len, with)
    }
    fn crc32c(&self, before: u32, input: &[u8]) -> u32 {
        self.file.crc32c(before, input)
    }
    fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
        ask_of(&self.of, format!("write {}", self.name));
        self.file.write(at, bytes)
    }
    fn grow(&mut self, len: u64) -> Result<(), Fault> {
        ask_of(&self.of, format!("grow {}", self.name));
        self.file.grow(len)
    }
    fn punch(&mut self, at: u64, len: u64) -> Result<(), Fault> {
        ask_of(&self.of, format!("punch {}", self.name));
        self.file.punch(at, len)
    }
    fn cut(&mut self, len: u64) -> Result<(), Fault> {
        ask_of(&self.of, format!("cut {}", self.name));
        self.file.cut(len)
    }
    fn sync(&mut self) -> Result<(), Fault> {
        ask_of(&self.of, format!("sync {}", self.name));
        self.file.sync()
    }
    fn syncs(&self) -> bool {
        self.file.syncs()
    }
}

impl System for Counted {
    type File = Counting;
    type Shared = <Process as System>::Shared;

    fn data(&mut self) -> Result<Self::File, Fault> {
        self.ask("data");
        let file = self.process.data()?;
        Ok(self.of(file, "data".into()))
    }
    fn segments(&self) -> Result<Vec<u64>, Fault> {
        self.ask("segments");
        self.process.segments()
    }
    fn segment(&mut self, number: u64, make: bool) -> Result<Option<Self::File>, Fault> {
        self.ask("segment");
        let file = self.process.segment(number, make)?;
        Ok(file.map(|file| self.of(file, format!("segment {number}"))))
    }
    fn delete_segment(&mut self, number: u64) -> Result<(), Fault> {
        self.ask("delete_segment");
        ask_of(&self.of, format!("delete segment {number}"));
        self.process.delete_segment(number)
    }
    fn sync_directory(&mut self) -> Result<(), Fault> {
        self.ask("sync_directory");
        ask_of(&self.of, "sync directory".into());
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
