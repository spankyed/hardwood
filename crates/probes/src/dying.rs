//! The real system, with a death at one call: what `hardwood_sys` does, made through a wrapper that counts every
//! call the kernel makes of the system, its files and its shared memory, and at the call of a given number kills
//! its own process before making it: by `SIGKILL` on Unix, as `kill -9` does, and by `TerminateProcess` on Windows,
//! as the task manager does. A run that numbers every step in turn has killed the kernel at each.
//!
//! The process dies there: no destructor runs, nothing is flushed, and every lock it held is let go by the system
//! as it would be for any process killed, on Windows some time after.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use hardwood_kernel::system::{Fault, File, How, Lock, Shared, System};

/// The count of calls made so far, and the number of the one the process dies at.
#[derive(Debug)]
pub struct Calls {
    made: AtomicU64,
    dies_at: u64,
}

impl Calls {
    /// No calls made yet, and death at the call numbered `dies_at`, the first being 0. `u64::MAX` for none.
    #[must_use]
    pub fn new(dies_at: u64) -> Arc<Calls> {
        Arc::new(Calls { made: AtomicU64::new(0), dies_at })
    }

    /// How many calls have been made.
    #[must_use]
    pub fn made(&self) -> u64 {
        self.made.load(Ordering::SeqCst)
    }

    /// One call is about to be made: if it is the one, the process dies now.
    fn call(&self) {
        if self.made.fetch_add(1, Ordering::SeqCst) == self.dies_at {
            die();
        }
    }
}

/// What a process that killed itself on Windows ends with, where nothing but the exit code says so.
pub const KILLED: u32 = 0x00DE_AD00;

/// End this process as one killed from outside is ended.
fn die() -> ! {
    #[cfg(unix)]
    // SAFETY: `raise` takes a signal number and nothing else; `SIGKILL` cannot be caught, and ends the process
    // before `raise` returns.
    unsafe {
        libc::raise(libc::SIGKILL);
    }
    #[cfg(windows)]
    // SAFETY: the handle is the process's own, which is always valid, and the call is given nothing else but the
    // exit code. It ends every thread of the process, this one too.
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        TerminateProcess(GetCurrentProcess(), KILLED);
    }
    // Nothing is run after it; a system that took a moment would find this thread doing nothing.
    loop {
        std::thread::park();
    }
}

/// Whether a process that ended so was killed by itself at a call.
#[must_use]
pub fn killed(status: std::process::ExitStatus) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        status.signal() == Some(libc::SIGKILL)
    }
    #[cfg(windows)]
    {
        status.code() == Some(KILLED.cast_signed())
    }
}

/// A system whose every call is counted, and which dies at the one [`Calls`] says.
pub struct Dying<S> {
    inner: S,
    calls: Arc<Calls>,
}

impl<S> Dying<S> {
    /// `inner`, counted by `calls`.
    pub fn new(inner: S, calls: Arc<Calls>) -> Dying<S> {
        Dying { inner, calls }
    }
}

/// A file of a [`Dying`] system.
pub struct DyingFile<F> {
    inner: F,
    calls: Arc<Calls>,
}

/// Shared memory of a [`Dying`] system.
pub struct DyingShared<W> {
    inner: W,
    calls: Arc<Calls>,
}

impl<F: File> File for DyingFile<F> {
    fn len(&self) -> u64 {
        self.calls.call();
        self.inner.len()
    }

    fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
        self.calls.call();
        self.inner.copy_out(at, into)
    }

    fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
        self.calls.call();
        self.inner.write(at, bytes)
    }

    fn grow(&mut self, len: u64) -> Result<(), Fault> {
        self.calls.call();
        self.inner.grow(len)
    }

    fn grow_from(&mut self, was: u64, len: u64) -> Result<(), Fault> {
        self.calls.call();
        self.inner.grow_from(was, len)
    }

    fn punch(&mut self, at: u64, len: u64) -> Result<(), Fault> {
        self.calls.call();
        self.inner.punch(at, len)
    }

    fn cut(&mut self, len: u64) -> Result<(), Fault> {
        self.calls.call();
        self.inner.cut(len)
    }

    fn sync(&mut self) -> Result<(), Fault> {
        self.calls.call();
        self.inner.sync()
    }
}

impl<W: Shared> Shared for DyingShared<W> {
    fn words(&self) -> usize {
        self.inner.words()
    }

    fn load(&self, word: usize) -> u64 {
        self.calls.call();
        self.inner.load(word)
    }

    fn store(&self, word: usize, value: u64) {
        self.calls.call();
        self.inner.store(word, value);
    }

    fn swap(&self, word: usize, current: u64, new: u64) -> Result<u64, u64> {
        self.calls.call();
        self.inner.swap(word, current, new)
    }

    fn add(&self, word: usize, more: u64) -> u64 {
        self.calls.call();
        self.inner.add(word, more)
    }
}

impl<S: System> System for Dying<S> {
    type File = DyingFile<S::File>;
    type Shared = DyingShared<S::Shared>;

    fn data(&mut self) -> Result<Self::File, Fault> {
        self.calls.call();
        let inner = self.inner.data()?;
        Ok(DyingFile { inner, calls: Arc::clone(&self.calls) })
    }

    fn segments(&self) -> Result<Vec<u64>, Fault> {
        self.calls.call();
        self.inner.segments()
    }

    fn segment(&mut self, number: u64, make: bool) -> Result<Option<Self::File>, Fault> {
        self.calls.call();
        let inner = self.inner.segment(number, make)?;
        Ok(inner.map(|inner| DyingFile { inner, calls: Arc::clone(&self.calls) }))
    }

    fn delete_segment(&mut self, number: u64) -> Result<(), Fault> {
        self.calls.call();
        self.inner.delete_segment(number)
    }

    fn sync_directory(&mut self) -> Result<(), Fault> {
        self.calls.call();
        self.inner.sync_directory()
    }

    fn shared(&mut self, words: usize) -> Result<Self::Shared, Fault> {
        self.calls.call();
        let inner = self.inner.shared(words)?;
        Ok(DyingShared { inner, calls: Arc::clone(&self.calls) })
    }

    fn slots(&mut self, of: u64, block: u32, words: usize) -> Result<Option<Self::Shared>, Fault> {
        self.calls.call();
        let inner = self.inner.slots(of, block, words)?;
        Ok(inner.map(|inner| DyingShared { inner, calls: Arc::clone(&self.calls) }))
    }

    fn me(&self) -> u64 {
        self.inner.me()
    }

    fn others(&self) -> Result<Vec<u64>, Fault> {
        self.calls.call();
        self.inner.others()
    }

    fn forget(&mut self, other: u64) -> Result<(), Fault> {
        self.calls.call();
        self.inner.forget(other)
    }

    fn lock(&mut self, which: Lock, how: How, wait: bool) -> Result<bool, Fault> {
        self.calls.call();
        self.inner.lock(which, how, wait)
    }

    fn unlock(&mut self, which: Lock) -> Result<(), Fault> {
        self.calls.call();
        self.inner.unlock(which)
    }

    fn wait(&self, word: usize, while_it_holds: u64, at_most: u64) -> Result<(), Fault> {
        self.calls.call();
        self.inner.wait(word, while_it_holds, at_most)
    }

    fn wake(&self, word: usize) -> Result<(), Fault> {
        self.calls.call();
        self.inner.wake(word)
    }

    fn now(&self) -> u64 {
        self.inner.now()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// A file that keeps what it was asked to punch and cut, and cuts.
    #[derive(Default)]
    struct Asked {
        len: u64,
        asked: RefCell<Vec<(&'static str, u64, u64)>>,
    }

    impl File for Asked {
        fn len(&self) -> u64 {
            self.len
        }

        fn copy_out(&self, _: u64, _: &mut [u8]) -> Result<(), Fault> {
            Ok(())
        }

        fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
            self.asked.borrow_mut().push(("write", at, bytes.len() as u64));
            Ok(())
        }

        fn grow(&mut self, len: u64) -> Result<(), Fault> {
            self.len = len;
            Ok(())
        }

        fn punch(&mut self, at: u64, len: u64) -> Result<(), Fault> {
            self.asked.borrow_mut().push(("punch", at, len));
            Ok(())
        }

        fn cut(&mut self, len: u64) -> Result<(), Fault> {
            self.asked.borrow_mut().push(("cut", len, 0));
            self.len = len;
            Ok(())
        }

        fn sync(&mut self) -> Result<(), Fault> {
            Ok(())
        }
    }

    /// A punch and a cut are each one call, counted, and made of the file inside: not zeros written, and not refused.
    #[test]
    fn a_punch_and_a_cut_are_counted_and_asked_of_the_file_inside() {
        let calls = Calls::new(u64::MAX);
        let mut file = DyingFile { inner: Asked { len: 8192, ..Asked::default() }, calls: Arc::clone(&calls) };
        assert_eq!(file.punch(4096, 4096), Ok(()));
        assert_eq!(file.cut(4096), Ok(()));
        assert_eq!(calls.made(), 2);
        assert_eq!(*file.inner.asked.borrow(), [("punch", 4096, 4096), ("cut", 4096, 0)]);
    }
}
