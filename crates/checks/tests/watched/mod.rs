//! A system each of whose calls is told to whoever watches it, before it is made and once it has been: what a check
//! counts calls with, kills a process at one of them with, or runs another process's step at.

use std::rc::Rc;

use hardwood_kernel::system::{Fault, File, How, Lock, Shared, System};

/// What a call is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(dead_code)] // Each check that has this module looks at some of it.
pub enum Call {
    Read,
    Write,
    Grow,
    Punch,
    Cut,
    Sync,
    SyncDirectory,
    Load,
    /// A store of a shared word, by its place.
    Store(usize),
    /// A swap of a shared word, by its place: set only if it is still what it was read as.
    Swap(usize),
    /// An add to a shared word, by its place: a count bumped (the wake word, the membership word).
    Add(usize),
    Lock(Lock, How),
    Unlock(Lock),
    Other,
}

/// What is told of each call.
pub trait Watcher {
    fn before(&self, call: Call) {
        let _ = call;
    }

    fn after(&self, call: Call) {
        let _ = call;
    }

    /// A write about to be made, of `len` bytes, to the data file or to another.
    fn writes(&self, data: bool, len: usize) {
        let _ = (data, len);
    }
}

/// A system that is watched.
pub struct Watched<S> {
    pub inner: S,
    pub by: Rc<dyn Watcher>,
}

pub struct WatchedFile<F> {
    inner: F,
    by: Rc<dyn Watcher>,
    /// Whether it is the data file.
    data: bool,
}

pub struct WatchedShared<W> {
    inner: W,
    by: Rc<dyn Watcher>,
}

fn told<T>(by: &Rc<dyn Watcher>, call: Call, made: impl FnOnce() -> T) -> T {
    by.before(call);
    let answered = made();
    by.after(call);
    answered
}

impl<F: File> File for WatchedFile<F> {
    fn len(&self) -> u64 {
        told(&self.by, Call::Other, || self.inner.len())
    }

    fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
        told(&self.by, Call::Read, || self.inner.copy_out(at, into))
    }

    fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
        self.by.writes(self.data, bytes.len());
        told(&self.by, Call::Write, || self.inner.write(at, bytes))
    }

    fn grow(&mut self, len: u64) -> Result<(), Fault> {
        told(&self.by, Call::Grow, || self.inner.grow(len))
    }

    fn punch(&mut self, at: u64, len: u64) -> Result<(), Fault> {
        told(&self.by, Call::Punch, || self.inner.punch(at, len))
    }

    fn cut(&mut self, len: u64) -> Result<(), Fault> {
        told(&self.by, Call::Cut, || self.inner.cut(len))
    }

    fn sync(&mut self) -> Result<(), Fault> {
        told(&self.by, Call::Sync, || self.inner.sync())
    }
}

impl<W: Shared> Shared for WatchedShared<W> {
    fn words(&self) -> usize {
        self.inner.words()
    }

    fn load(&self, word: usize) -> u64 {
        told(&self.by, Call::Load, || self.inner.load(word))
    }

    fn store(&self, word: usize, value: u64) {
        told(&self.by, Call::Store(word), || self.inner.store(word, value));
    }

    fn swap(&self, word: usize, current: u64, new: u64) -> Result<u64, u64> {
        told(&self.by, Call::Swap(word), || self.inner.swap(word, current, new))
    }

    fn add(&self, word: usize, more: u64) -> u64 {
        told(&self.by, Call::Add(word), || self.inner.add(word, more))
    }
}

impl<S: System> Watched<S> {
    fn file(&self, inner: S::File, data: bool) -> WatchedFile<S::File> {
        WatchedFile { inner, by: Rc::clone(&self.by), data }
    }

    fn memory(&self, inner: S::Shared) -> WatchedShared<S::Shared> {
        WatchedShared { inner, by: Rc::clone(&self.by) }
    }
}

impl<S: System> System for Watched<S> {
    type File = WatchedFile<S::File>;
    type Shared = WatchedShared<S::Shared>;

    fn data(&mut self) -> Result<Self::File, Fault> {
        let inner = told(&self.by, Call::Other, || self.inner.data())?;
        Ok(self.file(inner, true))
    }

    fn segments(&self) -> Result<Vec<u64>, Fault> {
        told(&self.by, Call::Other, || self.inner.segments())
    }

    fn segment(&mut self, number: u64, make: bool) -> Result<Option<Self::File>, Fault> {
        let inner = told(&self.by, Call::Other, || self.inner.segment(number, make))?;
        Ok(inner.map(|inner| self.file(inner, false)))
    }

    fn delete_segment(&mut self, number: u64) -> Result<(), Fault> {
        told(&self.by, Call::Write, || self.inner.delete_segment(number))
    }

    fn sync_directory(&mut self) -> Result<(), Fault> {
        told(&self.by, Call::SyncDirectory, || self.inner.sync_directory())
    }

    fn shared(&mut self, words: usize) -> Result<Self::Shared, Fault> {
        let inner = told(&self.by, Call::Other, || self.inner.shared(words))?;
        Ok(self.memory(inner))
    }

    fn slots(&mut self, of: u64, block: u32, words: usize) -> Result<Option<Self::Shared>, Fault> {
        let inner = told(&self.by, Call::Other, || self.inner.slots(of, block, words))?;
        Ok(inner.map(|inner| self.memory(inner)))
    }

    fn me(&self) -> u64 {
        self.inner.me()
    }

    fn others(&self) -> Result<Vec<u64>, Fault> {
        told(&self.by, Call::Other, || self.inner.others())
    }

    fn forget(&mut self, other: u64) -> Result<(), Fault> {
        told(&self.by, Call::Other, || self.inner.forget(other))
    }

    fn lock(&mut self, which: Lock, how: How, wait: bool) -> Result<bool, Fault> {
        told(&self.by, Call::Lock(which, how), || self.inner.lock(which, how, wait))
    }

    fn unlock(&mut self, which: Lock) -> Result<(), Fault> {
        told(&self.by, Call::Unlock(which), || self.inner.unlock(which))
    }

    fn wait(&self, word: usize, while_it_holds: u64, at_most: u64) -> Result<(), Fault> {
        told(&self.by, Call::Other, || self.inner.wait(word, while_it_holds, at_most))
    }

    fn wake(&self, word: usize) -> Result<(), Fault> {
        told(&self.by, Call::Other, || self.inner.wake(word))
    }

    fn now(&self) -> u64 {
        self.inner.now()
    }
}
