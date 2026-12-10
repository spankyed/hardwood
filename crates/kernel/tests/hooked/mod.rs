//! A process that does something else of a check's choosing at calls of its choosing: what another process does
//! there, made to happen and not waited for.

use std::cell::RefCell;

use hardwood_kernel::system::{Fault, How, Lock, System};
use hardwood_sim::machine::Process;

/// A call the hook is told of.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Call {
    /// The data file was opened.
    Data,
    /// The segments were listed.
    Listed,
    /// A segment was opened, or found gone.
    Opened,
    /// A lock is to be asked for, and waited for or not.
    Locking(Lock, bool),
}

/// A process, and what goes on at its calls.
pub struct Hooked<'m> {
    pub process: Process,
    pub hook: RefCell<Box<dyn FnMut(Call) + 'm>>,
}

impl<'m> Hooked<'m> {
    pub fn new(process: Process, hook: impl FnMut(Call) + 'm) -> Hooked<'m> {
        Hooked { process, hook: RefCell::new(Box::new(hook)) }
    }

    fn at(&self, call: Call) {
        (self.hook.borrow_mut())(call);
    }
}

impl System for Hooked<'_> {
    type File = <Process as System>::File;
    type Shared = <Process as System>::Shared;

    fn data(&mut self) -> Result<Self::File, Fault> {
        let opened = self.process.data();
        self.at(Call::Data);
        opened
    }

    fn segments(&self) -> Result<Vec<u64>, Fault> {
        let listed = self.process.segments();
        self.at(Call::Listed);
        listed
    }

    fn segment(&mut self, number: u64, make: bool) -> Result<Option<Self::File>, Fault> {
        let opened = self.process.segment(number, make);
        self.at(Call::Opened);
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
        self.at(Call::Locking(which, wait));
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
