//! A system that is lent is a system: each call made of the one it is lent to reaches the one that lent it.

use std::cell::RefCell;

use hardwood_kernel::system::{Fault, How, Lock, System};
use hardwood_sim::machine::{Machine, Process};

struct Told {
    process: Process,
    calls: RefCell<Vec<&'static str>>,
}

impl Told {
    fn told(&self, call: &'static str) {
        self.calls.borrow_mut().push(call);
    }
}

impl System for Told {
    type File = <Process as System>::File;
    type Shared = <Process as System>::Shared;

    fn data(&mut self) -> Result<Self::File, Fault> {
        self.told("data");
        self.process.data()
    }

    fn segments(&self) -> Result<Vec<u64>, Fault> {
        self.told("segments");
        Ok(vec![3, 4])
    }

    fn segment(&mut self, number: u64, make: bool) -> Result<Option<Self::File>, Fault> {
        self.told("segment");
        assert_eq!((number, make), (3, false));
        Ok(None)
    }

    fn delete_segment(&mut self, number: u64) -> Result<(), Fault> {
        self.told("delete_segment");
        assert_eq!(number, 4);
        Err(Fault::Full)
    }

    fn sync_directory(&mut self) -> Result<(), Fault> {
        self.told("sync_directory");
        Err(Fault::Full)
    }

    fn shared(&mut self, words: usize) -> Result<Self::Shared, Fault> {
        self.told("shared");
        self.process.shared(words)
    }

    fn slots(&mut self, of: u64, block: u32, words: usize) -> Result<Option<Self::Shared>, Fault> {
        self.told("slots");
        assert_eq!((of, block, words), (7, 2, 8));
        Ok(None)
    }

    fn me(&self) -> u64 {
        self.told("me");
        41
    }

    fn others(&self) -> Result<Vec<u64>, Fault> {
        self.told("others");
        Ok(vec![5])
    }

    fn forget(&mut self, other: u64) -> Result<(), Fault> {
        self.told("forget");
        assert_eq!(other, 5);
        Err(Fault::Full)
    }

    fn lock(&mut self, which: Lock, how: How, wait: bool) -> Result<bool, Fault> {
        self.told("lock");
        assert_eq!((which, how, wait), (Lock::Writer, How::Shared, true));
        Ok(false)
    }

    fn unlock(&mut self, which: Lock) -> Result<(), Fault> {
        self.told("unlock");
        assert_eq!(which, Lock::Recovery);
        Err(Fault::Full)
    }

    fn wait(&self, word: usize, while_it_holds: u64, at_most: u64) -> Result<(), Fault> {
        self.told("wait");
        assert_eq!((word, while_it_holds, at_most), (1, 2, 3));
        Err(Fault::Full)
    }

    fn wake(&self, word: usize) -> Result<(), Fault> {
        self.told("wake");
        assert_eq!(word, 6);
        Err(Fault::Full)
    }

    fn now(&self) -> u64 {
        self.told("now");
        77
    }
}

/// Every call, made of a system, and what each answered.
fn each<S: System>(mut system: S) {
    let full = Err(Fault::Full);
    assert!(system.data().is_ok());
    assert_eq!(system.segments(), Ok(vec![3, 4]));
    assert!(matches!(system.segment(3, false), Ok(None)));
    assert_eq!(system.delete_segment(4), full);
    assert_eq!(system.sync_directory(), full);
    assert!(system.shared(8).is_ok());
    assert!(matches!(system.slots(7, 2, 8), Ok(None)));
    assert_eq!(system.me(), 41);
    assert_eq!(system.others(), Ok(vec![5]));
    assert_eq!(system.forget(5), full);
    assert_eq!(system.lock(Lock::Writer, How::Shared, true), Ok(false));
    assert_eq!(system.unlock(Lock::Recovery), full);
    assert_eq!(system.wait(1, 2, 3), full);
    assert_eq!(system.wake(6), full);
    assert_eq!(system.now(), 77);
}

#[test]
fn each_call_of_a_system_that_is_lent_reaches_the_one_that_lent_it() {
    let mut told = Told { process: Machine::new().process(), calls: RefCell::new(Vec::new()) };
    each(&mut told);
    let calls = [
        "data",
        "segments",
        "segment",
        "delete_segment",
        "sync_directory",
        "shared",
        "slots",
        "me",
        "others",
        "forget",
        "lock",
        "unlock",
        "wait",
        "wake",
        "now",
    ];
    assert_eq!(told.calls.into_inner(), calls);
}
