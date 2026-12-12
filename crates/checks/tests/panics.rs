//! A panic at each of the kernel's calls of its system, in turn, inside a commit, a commit of many records, a
//! checkpoint, a sync, and a write held open across calls (`Hold::begin`, the tree's calls, `Hold::commit`): at its own code's, and not only in the closure a caller gave it. Whatever the panic was
//! under, the process goes on: the writer lock is not left held, what the write had done is undone or committed
//! whole, the next write of the same process and of another is made, and a recovery after a loss of power finds the
//! same rows.
//!
//! A wrapper counts every call the kernel makes of the system, of its files and of its memory, and at the one
//! numbered panics before making it, once. Letting go of a lock is not a call that can fail or panic here: a system
//! that panicked letting go would leave nothing to guard.

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use hardwood_kernel::commit::{Error, Hold};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::{Fault, File, How, Lock, Shared, System};
use hardwood_kernel::tree::At;
use hardwood_sim::machine::{Machine, Process};

const WHICH: [u8; 16] = *b"panics at a call";

/// The steps of a run, each a write or a request: [`run`].
const STEPS: u8 = 7;

#[derive(Debug)]
struct Calls {
    made: AtomicU64,
    panics_at: AtomicU64,
}

impl Calls {
    fn new() -> Arc<Calls> {
        Arc::new(Calls { made: AtomicU64::new(0), panics_at: AtomicU64::new(u64::MAX) })
    }

    /// Panic at the call made `n` from now.
    fn panic_after(&self, n: u64) {
        self.panics_at.store(self.made.load(Ordering::SeqCst) + n, Ordering::SeqCst);
    }

    fn call(&self) {
        let made = self.made.fetch_add(1, Ordering::SeqCst);
        if made == self.panics_at.load(Ordering::SeqCst) && !std::thread::panicking() {
            panic!("at call {made}");
        }
    }
}

struct Panicking<S> {
    inner: S,
    calls: Arc<Calls>,
}

struct PanickingFile<F> {
    inner: F,
    calls: Arc<Calls>,
}

struct PanickingShared<W> {
    inner: W,
    calls: Arc<Calls>,
}

impl<F: File> File for PanickingFile<F> {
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

impl<W: Shared> Shared for PanickingShared<W> {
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

impl<S: System> System for Panicking<S> {
    type File = PanickingFile<S::File>;
    type Shared = PanickingShared<S::Shared>;

    fn data(&mut self) -> Result<Self::File, Fault> {
        self.calls.call();
        let inner = self.inner.data()?;
        Ok(PanickingFile { inner, calls: Arc::clone(&self.calls) })
    }

    fn segments(&self) -> Result<Vec<u64>, Fault> {
        self.calls.call();
        self.inner.segments()
    }

    fn segment(&mut self, number: u64, make: bool) -> Result<Option<Self::File>, Fault> {
        self.calls.call();
        let inner = self.inner.segment(number, make)?;
        Ok(inner.map(|inner| PanickingFile { inner, calls: Arc::clone(&self.calls) }))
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
        Ok(PanickingShared { inner, calls: Arc::clone(&self.calls) })
    }

    fn slots(&mut self, of: u64, block: u32, words: usize) -> Result<Option<Self::Shared>, Fault> {
        self.calls.call();
        let inner = self.inner.slots(of, block, words)?;
        Ok(inner.map(|inner| PanickingShared { inner, calls: Arc::clone(&self.calls) }))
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

/// What one operation wrote: the keys it put, and whether a write of it was acknowledged, refused, or left unknown
/// by a panic.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Made {
    Yes,
    No,
    Unknown,
}

fn rows<S: System>(hold: &mut Hold<S>) -> BTreeMap<Vec<u8>, usize> {
    let all = (std::ops::Bound::Unbounded, std::ops::Bound::Unbounded);
    match hold.tree().scan(At::Newest, b"t", &all, false, usize::MAX) {
        Err(hardwood_kernel::tree::Error::NoSuchTree) => BTreeMap::new(),
        rows => rows.expect("it is read").into_iter().map(|(key, value)| (key, value.len())).collect(),
    }
}

/// The keys of each write, and the bytes of each value, of what one run does.
type Write = Vec<(Vec<u8>, usize)>;

/// Whether the rows are those of the writes made, and of the ones unknown each whole or not at all, and no others.
fn whole(found: &BTreeMap<Vec<u8>, usize>, writes: &[(Write, Made)], at: &str) {
    let mut left = found.clone();
    for (write, made) in writes {
        let there = write.iter().filter(|(key, len)| left.get(key) == Some(len)).count();
        match made {
            Made::Yes => assert_eq!(there, write.len(), "{at}: a write made is not all there: {write:?}"),
            Made::No => assert_eq!(there, 0, "{at}: a write refused is there: {write:?}"),
            Made::Unknown => assert!(there == 0 || there == write.len(), "{at}: part of a write is there: {write:?}"),
        }
        for (key, _) in write {
            left.remove(key);
        }
    }
    assert!(left.is_empty(), "{at}: rows no write made: {left:?}");
}

fn run(n: u64) -> (bool, usize) {
    let machine = Machine::new();
    let calls = Calls::new();
    let panicking = |process| Panicking { inner: process, calls: Arc::clone(&calls) };
    let mut hold = Hold::make(panicking(machine.process()), 4096, WHICH, LEAST, 1).expect("it is made");
    let mut other = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
    hold.transact(|db| db.put(b"t", b"first", b"it")).expect("it is committed");
    let mut writes: Vec<(Write, Made)> = vec![(vec![(b"first".to_vec(), 2)], Made::Yes)];
    calls.panic_after(n);
    let mut panicked = false;
    let mut at_call = 0;
    // Whether a step is inside the tree's calls of a write held open across calls, which no guard of the hold's is
    // around: a panic there leaves the write open, and only the caller lets it go.
    let putting = std::cell::Cell::new(false);
    for step in 0..STEPS {
        putting.set(false);
        let at = format!("call {n}, step {step}");
        let write: Write = match step {
            1 => (0..4u8).map(|part| (vec![step, part], 300 << 10)).collect(),
            2 | 4 | 5 => Vec::new(),
            _ => vec![(vec![step], 8)],
        };
        let mut again = || -> Result<(), Error> {
            match step {
                2 | 5 => hold.checkpoint().map(|_| ()),
                4 => hold.sync().map(|_| ()),
                // A write held open across calls: begun, its rows put by the tree's calls, and committed. One the tree
                // refuses is given up, as a caller's is.
                6 => {
                    hold.begin()?;
                    putting.set(true);
                    let put = write
                        .iter()
                        .try_for_each(|(key, len)| hold.tree().put(b"t", key, &vec![step; *len]).map(|_| ()));
                    putting.set(false);
                    match put {
                        Ok(()) => hold.commit().map(|_| ()),
                        Err(refused) => {
                            let _ = hold.give_up();
                            Err(refused.into())
                        }
                    }
                }
                _ => hold
                    .transact(|db| {
                        for (key, len) in &write {
                            db.put(b"t", key, &vec![step; *len])?;
                        }
                        Ok(())
                    })
                    .map(|_| ()),
            }
        };
        let answered = catch_unwind(AssertUnwindSafe(&mut again));
        let mut made = match &answered {
            Ok(Ok(())) => Made::Yes,
            Ok(Err(_)) => Made::No,
            Err(payload) => {
                // Only the panic this test makes is looked for: any other is the kernel's or the system's, and
                // fails, as one a step before left behind does.
                let said = payload.downcast_ref::<String>().map(String::as_str).unwrap_or("a panic without a message");
                let before = if panicked {
                    format!("the planted one came in step {at_call}")
                } else {
                    "none came before".into()
                };
                assert!(said.starts_with("at call "), "{at}: a panic this test did not make: {said} ({before})");
                panicked = true;
                at_call = step;
                // A write held open that a panic came inside the tree's calls of is let go of, as a caller that
                // catches it does. One that came inside `begin`, `commit` or `give_up` is not: each has a guard of
                // its own that lets the write go, and the test holds that it did.
                if putting.get() {
                    hold.abandon();
                }
                Made::Unknown
            }
        };
        // A session a panic poisoned, if one did, is recovered, as any caller of a poisoned one does.
        if let Ok(Err(Error::Poisoned)) = answered {
            hold.recover().unwrap_or_else(|failed| panic!("{at}: {failed:?}"));
            hold_again(&mut hold, &write, step, &at);
            made = Made::Yes;
        }
        if !write.is_empty() || panicked {
            writes.push((write, made));
        }
        // What this process does next, and another: neither waits on a lock the panic left held.
        let seq = other.catch_up().unwrap_or_else(|failed| panic!("{at}: another process: {failed:?}"));
        whole(&rows(&mut other), &writes, &format!("{at}, another process at {seq:?}"));
    }
    // Past here, nothing panics: this process goes on, and another, and a loss of power.
    calls.panics_at.store(u64::MAX, Ordering::SeqCst);
    let key = b"after".to_vec();
    hold.transact(|db| db.put(b"t", &key, b"it")).unwrap_or_else(|failed| panic!("call {n}: this process: {failed:?}"));
    writes.push((vec![(key, 2)], Made::Yes));
    let key = b"after too".to_vec();
    other
        .transact(|db| db.put(b"t", &key, b"it"))
        .unwrap_or_else(|failed| panic!("call {n}: another process: {failed:?}"));
    writes.push((vec![(key, 2)], Made::Yes));
    whole(&rows(&mut other), &writes, &format!("call {n}, at the end"));
    other.sync().expect("it syncs");
    drop((hold, other));
    machine.restart(0);
    let mut opened =
        Hold::open(machine.process(), WHICH, LEAST).unwrap_or_else(|failed| panic!("call {n}: {failed:?}"));
    whole(&rows(&mut opened), &writes, &format!("call {n}, recovered"));
    (panicked, usize::from(at_call))
}

fn hold_again(hold: &mut Hold<Panicking<Process>>, write: &Write, step: u8, at: &str) {
    hold.transact(|db| {
        for (key, len) in write {
            db.put(b"t", key, &vec![step; *len])?;
        }
        Ok(())
    })
    .unwrap_or_else(|failed| panic!("{at}, after recovering: {failed:?}"));
}

/// A punch and a cut are each a call a panic may come at, and are made of the file inside: the cut shortens it.
#[test]
fn a_punch_and_a_cut_are_calls_and_are_made() {
    let calls = Calls::new();
    let mut file = PanickingFile { inner: hardwood_sim::Sim::new(), calls: Arc::clone(&calls) };
    file.grow(8192).expect("grown");
    calls.panic_after(1);
    file.punch(0, 4096).expect("punched");
    let cut = catch_unwind(AssertUnwindSafe(|| file.cut(4096)));
    assert!(cut.is_err(), "the panic came at the cut");
    file.cut(4096).expect("cut");
    assert_eq!(file.inner.asked(hardwood_sim::Call::Punch), (1, 0));
    assert_eq!(file.inner.asked(hardwood_sim::Call::Cut), (1, 0));
    assert_eq!(file.inner.len(), 4096);
}

#[test]
fn a_panic_at_each_call_leaves_this_process_and_every_other_to_go_on() {
    // The panics are looked for, and not told on.
    let told = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        let expected = panic.payload().downcast_ref::<String>().is_some_and(|said| said.starts_with("at call "));
        if !expected {
            told(panic);
        }
    }));
    let mut steps = BTreeMap::new();
    let mut panics = 0;
    for n in 0.. {
        let (panicked, step) = run(n);
        if panicked {
            panics += 1;
            *steps.entry(step).or_insert(0) += 1;
        } else {
            break;
        }
    }
    assert!(panics > 100, "{panics} panics, by step {steps:?}");
    // Every step met a panic at one of its calls, the write held open across calls among them.
    assert!((0..STEPS).all(|step| steps.contains_key(&usize::from(step))), "{panics} panics, by step {steps:?}");
    eprintln!("panics by step: {steps:?}");
}
