//! Processes attached to one session, and what one of them does to the rest: a sync that fails and the recovery
//! after it, a checkpointer that stalls or dies at any of its calls, and holders of what a writer would reuse.

use crate::watched;

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::ops::Bound;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use hardwood_checks::Drawn;
use hardwood_format::journal::Kind;
use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Durability, Error, Hold, Reader};
use hardwood_kernel::journal::{Journal, LEAST};
use hardwood_kernel::lockfile::{GENERATION, WAKE};
use hardwood_kernel::store;
use hardwood_kernel::system::{File as _, Lock, System};
use hardwood_kernel::tree::{self, At};
use hardwood_sim::Syncing;
use hardwood_sim::machine::{Machine, Name, Process};
use hardwood_sim::schedule::{self, Deaths, Ended, Part};
use watched::{Call, Watched, Watcher};

const WHICH: [u8; 16] = *b"attached at once";
const PAGE: u32 = 4096;
const TREE: &[u8] = b"t";
type Rows = BTreeMap<Vec<u8>, Vec<u8>>;

fn everything() -> (Bound<Vec<u8>>, Bound<Vec<u8>>) {
    (Bound::Unbounded, Bound::Unbounded)
}

fn rows_of<S: System>(hold: &mut Hold<S>) -> Rows {
    hold.catch_up().expect("it follows the newest commit");
    let rows = hold.tree().scan(At::Newest, TREE, &everything(), false, usize::MAX).expect("it is read");
    rows.into_iter().collect()
}

// ---- A sync that fails, with every process attached.

/// What every process of a run is seen to do, each at a time of one clock.
#[derive(Default)]
struct Log {
    now: u64,
    /// Each recovery that ended: when its process had the recovery lock, when it had the writer lock or wrote
    /// anything, and when it stored the generation, which ends it. The flag is set from before the first, and the
    /// last clears it.
    recoveries: Vec<(u64, u64, u64)>,
    /// Each read given: whose, and from when it was attached; the snapshot's number and the value it had; and when
    /// each of its pages was read.
    reads: Vec<(u64, u64, Seq, u8, Vec<u64>)>,
    /// Each commit answered: its number, its value, and when it stored each word.
    commits: Vec<(u64, u64, Seq, u8, Vec<u64>)>,
    poisoned: u64,
    expired: u64,
    /// How many answers were that a page is not what its parent says.
    refused: u64,
}

/// When one process made each call, of what it is doing now.
struct Times {
    log: Arc<Mutex<Log>>,
    pages: RefCell<Vec<u64>>,
    stores: RefCell<Vec<u64>>,
    recovery_lock: Cell<u64>,
    /// When it last stored the generation, as a recovery ends: none if it did not.
    recovered: Cell<u64>,
    hands_on: Cell<u64>,
}

impl Times {
    fn begin(&self) {
        self.pages.borrow_mut().clear();
        self.stores.borrow_mut().clear();
        self.recovery_lock.set(0);
        self.recovered.set(0);
        self.hands_on.set(0);
    }
}

impl Watcher for Times {
    fn after(&self, call: Call) {
        let mut log = self.log.lock().expect("held");
        log.now += 1;
        let now = log.now;
        match call {
            Call::Read => self.pages.borrow_mut().push(now),
            // A recovery ends by storing the generation one more and the flag clear, and nothing else stores it but
            // a recovery that lays the file out first: a poisoning swaps it. So a recovery is told by that store, and
            // not by whether it stored anything: one that finds another has finished it takes the writer lock to see
            // so, and its take stores who holds the lock (seed 110 of the case below, reached first in a release
            // build), as an open that forgets a gone process adds to the membership word.
            Call::Store(word) => {
                if word == GENERATION {
                    self.recovered.set(now);
                }
                self.stores.borrow_mut().push(now);
            }
            Call::Swap(_) => self.stores.borrow_mut().push(now),
            // The wake word is bumped after a lock is let go, and sets no state of the session's: a commit's wake may
            // come after a recovery has taken the writer lock its commit let go of. Any other add is a store.
            Call::Add(word) if word != WAKE => self.stores.borrow_mut().push(now),
            // What a recovery has its hands on it has from when it took this, not from one another got to first.
            Call::Lock(Lock::Recovery, _) => {
                self.recovery_lock.set(now);
                self.hands_on.set(0);
                self.recovered.set(0);
            }
            _ => {}
        }
        if matches!(
            call,
            Call::Lock(Lock::Writer, _)
                | Call::Store(_)
                | Call::Swap(_)
                | Call::Add(_)
                | Call::Write
                | Call::Punch
                | Call::Cut
        ) && self.hands_on.get() == 0
        {
            self.hands_on.set(now);
        }
    }
}

const ROWS: u8 = 60;

fn hold_on<S: System>(system: &S) -> bool {
    system.segments().is_ok()
}

/// A process's part: it commits, reads, syncs, and recovers where it is told the session is poisoned, until it is
/// expired. A commit puts one value under every key, so a read that has two is of no commit.
fn works(draws: u64, log: Arc<Mutex<Log>>, numbers: Arc<Mutex<u8>>, writes: bool, late: bool) -> Part {
    Box::new(move |process: &mut Process| {
        let me = process.me();
        let mut draws = Drawn::new(draws);
        let times = Rc::new(Times {
            log: Arc::clone(&log),
            pages: RefCell::default(),
            stores: RefCell::default(),
            recovery_lock: Cell::new(0),
            recovered: Cell::new(0),
            hands_on: Cell::new(0),
        });
        let watched = Watched { inner: process, by: Rc::clone(&times) as Rc<dyn Watcher> };
        // Some come late: by then a recovery may be under way, and they wait for it, or have one to finish.
        if late {
            for _ in 0..draws.below(500) {
                let _ = hold_on(&watched);
            }
        }
        let mut hold = match Hold::open(watched, WHICH, LEAST) {
            Ok(hold) => hold,
            // It came to one it was to finish, and its sync was refused.
            Err(Error::Poisoned) => return,
            Err(failed) => panic!("process {me} does not open: {failed:?}"),
        };
        // One that opened a poisoned session may have recovered it, and its recovery ended where it stored the
        // generation.
        if times.recovered.get() != 0 {
            let recovery = (times.recovery_lock.get(), times.hands_on.get(), times.recovered.get());
            log.lock().expect("held").recoveries.push(recovery);
        }
        let attached = log.lock().expect("held").now;
        for _ in 0..14 {
            times.begin();
            let did = match draws.below(if writes { 5 } else { 2 }) {
                0 | 1 => hold.read().and_then(|mut snapshot| {
                    // Some snapshots are held a while.
                    for _ in 0..draws.below(6) {
                        let _ = snapshot.read(|db| db.get(At::Newest, TREE, &[0]))?;
                    }
                    times.pages.borrow_mut().clear();
                    let rows = snapshot.read(|db| db.scan(At::Newest, TREE, &everything(), false, usize::MAX))?;
                    let value = rows.first().map_or(0, |(_, value)| value[0]);
                    assert!(rows.len() == usize::from(ROWS), "process {me}: {} rows", rows.len());
                    assert!(
                        rows.iter().all(|(_, read)| read.iter().all(|byte| *byte == value)),
                        "process {me}: a read of two commits"
                    );
                    let pages = times.pages.borrow().clone();
                    log.lock().expect("held").reads.push((me, attached, snapshot.seq(), value, pages));
                    Ok(())
                }),
                2 | 3 => {
                    let value = {
                        let mut number = numbers.lock().expect("held");
                        *number += 1;
                        *number
                    };
                    hold.transact(|db| {
                        for n in 0..ROWS {
                            db.put(TREE, &[n], &[value; 300])?;
                        }
                        Ok(())
                    })
                    .map(|(seq, ())| {
                        let stores = times.stores.borrow().clone();
                        log.lock().expect("held").commits.push((me, attached, seq, value, stores));
                    })
                }
                _ => match draws.once_in(3) {
                    true => hold.checkpoint().map(drop),
                    false => hold.sync().map(drop),
                },
            };
            match did {
                Ok(()) => {}
                Err(Error::Poisoned) => {
                    log.lock().expect("held").poisoned += 1;
                    times.begin();
                    // Whether it was this process that recovered is whether it stored the generation, and did not find
                    // the flag cleared by another.
                    match hold.recover() {
                        Ok(_) => {
                            if times.recovered.get() != 0 {
                                let recovery = (times.recovery_lock.get(), times.hands_on.get(), times.recovered.get());
                                log.lock().expect("held").recoveries.push(recovery);
                            }
                            // It goes on, attached under the new generation: what it did before is of the old.
                            return;
                        }
                        Err(Error::Expired) => {
                            log.lock().expect("held").expired += 1;
                            return;
                        }
                        Err(Error::Poisoned) => {}
                        Err(failed) => panic!("process {me}: a recovery: {failed:?}"),
                    }
                }
                Err(Error::Expired) => {
                    log.lock().expect("held").expired += 1;
                    return;
                }
                // Between a sync that fails and the flag it sets, a page the system gave up on and has let go of is
                // read as it was, which its parent does not say it is: a refusal, and the flag follows.
                Err(Error::Tree(tree::Error::Store(store::Error::Damaged { .. }) | tree::Error::NotTheTree(_))) => {
                    log.lock().expect("held").refused += 1;
                }
                Err(failed) => panic!("process {me}: {failed:?}"),
            }
        }
    })
}

/// A part that is the system: it fails a sync at some time, and lets go of what it gave up on at some other.
fn fails(draws: u64) -> Part {
    Box::new(move |process: &mut Process| {
        let machine = process.machine().clone();
        let mut draws = Drawn::new(draws);
        let wait = |process: &mut Process, turns: u64| (0..turns).for_each(|_| drop(process.segments()));
        wait(process, draws.below(200));
        let name = if draws.once_in(3) { Name::Data } else { Name::Segment(0) };
        if machine.names().contains(&name) {
            machine.refuse_next_sync(name);
        }
        for _ in 0..20 {
            wait(process, draws.below(60));
            // A page is let go of only if it is clean: what a failed sync gave up on is.
            machine.evict(Name::Data);
        }
    })
}

/// A sync fails while processes read, commit, sync and checkpoint, one holds a snapshot and one is idle, in an
/// order drawn from a seed. Every read given is of one commit, and the pages of none were read once a recovery
/// had begun; no word of a commit answered was stored once a recovery had its hands on the session, or after;
/// and the recovery ends, though the idle process and the one with a snapshot never do a thing.
// holds: poison.recovers-with-processes-attached
#[test]
fn a_recovery_with_every_process_attached_gives_no_read_and_lets_no_commit_through() {
    let (mut recoveries, mut expired, mut poisoned, mut reads, mut commits, mut during) = (0, 0, 0, 0, 0, 0);
    for seed in 0..150 {
        let mut drawn = Drawn::new(seed);
        let machine = Machine::new();
        machine.draw_from(seed);
        let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        let (first, ()) = maker
            .transact(|db| {
                for n in 0..ROWS {
                    db.put(TREE, &[n], &[1; 300])?;
                }
                Ok(())
            })
            .expect("it is committed");
        if drawn.once_in(2) {
            maker.checkpoint().expect("a checkpoint");
        }
        machine.sync_as(Syncing::AsLinux);
        let log = Arc::new(Mutex::new(Log::default()));
        let numbers = Arc::new(Mutex::new(1));
        let mut parts: Vec<Part> = vec![fails(drawn.number())];
        for (writes, late) in [(true, false), (true, false), (false, false), (true, true), (false, true)] {
            parts.push(works(drawn.number(), Arc::clone(&log), Arc::clone(&numbers), writes, late));
        }
        // One that is there and does nothing, and one that holds a snapshot and does nothing.
        for holds in [false, true] {
            parts.push(Box::new(move |process: &mut Process| {
                let Ok(mut hold) = Hold::join(process, WHICH, LEAST, 1) else { return };
                if holds && let Ok(snapshot) = hold.read() {
                    std::mem::forget(snapshot);
                }
            }));
        }
        let outcome = schedule::run(&machine, drawn.number(), Deaths::None, parts);
        assert_eq!(outcome.finding, None, "seed {seed}");
        assert!(outcome.ended.values().all(|ended| *ended == Ended::Finished), "seed {seed}: {:?}", outcome.ended);
        let log = log.lock().expect("held");
        let values: BTreeMap<Seq, u8> =
            log.commits.iter().map(|(_, _, seq, value, _)| (*seq, *value)).chain([(first, 1)]).collect();
        assert_eq!(values.len(), log.commits.len() + 1, "seed {seed}: a number was given twice");
        for (me, attached, seq, value, pages) in &log.reads {
            if let Some(left) = values.get(seq) {
                assert_eq!(left, value, "seed {seed}: process {me} read {seq:?}");
            }
            for (begun, _, ended) in &log.recoveries {
                let within = pages.iter().filter(|at| *at >= begun && *at <= ended).count();
                assert_eq!(within, 0, "seed {seed}: process {me} was given a read it made while a recovery ran");
                assert!(
                    attached > ended || pages.iter().all(|at| at < begun),
                    "seed {seed}: process {me} was given a read after a recovery expired it"
                );
            }
        }
        for (me, attached, seq, _, stores) in &log.commits {
            for (_, hands_on, ended) in &log.recoveries {
                assert!(
                    stores.iter().all(|at| at < hands_on || (*attached > *ended && at > ended)),
                    "seed {seed}: process {me} committed {seq:?} after a recovery had its hands on the session"
                );
            }
        }
        if !log.recoveries.is_empty() {
            let (begun, _, ended) = log.recoveries[0];
            during += u64::from(ended > begun + 1);
        }
        recoveries += log.recoveries.len();
        expired += log.expired;
        poisoned += log.poisoned;
        reads += log.reads.len();
        commits += log.commits.len();
        if log.refused > 0 {
            let looking = Hold::open(machine.process(), WHICH, LEAST).expect("it joins");
            let generation = looking.lock_file().generation();
            assert!(
                generation.poisoned || generation.number > 0,
                "seed {seed}: a page was not what its parent says, and no sync had failed"
            );
        }
        // The flag is not left set where a process found it: whoever it is finishes.
        if log.poisoned > 0 {
            assert!(!log.recoveries.is_empty(), "seed {seed}: poisoned, and nobody recovered it");
        }
        // What is there after is a commit, whole.
        let mut after = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
        let rows = rows_of(&mut after);
        let value = rows.values().next().expect("a row")[0];
        assert!(rows.len() == usize::from(ROWS) && rows.values().all(|read| read == &[value; 300]), "seed {seed}");
    }
    assert!(recoveries > 60 && expired > 60 && poisoned > 60, "{recoveries} {expired} {poisoned}");
    assert!(reads > 1_500 && commits > 500 && during > 60, "{reads} {commits} {during}");
}

/// A recovery with processes attached, stopped at each of its calls in turn, or dead there. A process attached
/// before, which holds a snapshot, is given nothing by it and begins no read; one that tries to commit, where it
/// does not wait, is refused; one that attaches finds a session that is whole or one to finish. Then the recovery
/// goes on and ends, or, where it died, another finishes it, and what is there is every commit.
// holds: poison.recovers-with-processes-attached
#[test]
fn a_recovery_stopped_or_dead_at_any_call_gives_nothing_to_those_attached() {
    let (mut stopped, mut died) = (0, 0);
    for dies in [false, true] {
        for call in 0.. {
            let at = format!("dies {dies}, call {call}");
            let machine = Machine::new();
            machine.sync_as(Syncing::AsLinux);
            let by = Stalls::new();
            let watched = Watched { inner: machine.process(), by: Rc::clone(&by) as Rc<dyn Watcher> };
            let me = watched.inner.me();
            let mut first = Hold::make(watched, PAGE, WHICH, LEAST, 1).expect("it is made");
            for n in 0..20_u8 {
                first.transact(|db| db.put(TREE, &[n], &[n; 300])).expect("it is committed");
                if n == 5 {
                    first.checkpoint().expect("a checkpoint");
                }
            }
            first.sync().expect("it is synced");
            let wanted = rows_of(&mut first);
            let mut other = Hold::open(machine.process(), WHICH, LEAST).expect("it joins");
            other.catch_up().expect("it follows");
            let mut snapshot = other.read().expect("a snapshot");
            // The data file's sync fails, and the system lets go of what it gave up on.
            machine.refuse_next_sync(Name::Data);
            assert_eq!(first.checkpoint(), Err(Error::Poisoned), "{at}");
            machine.evict(Name::Data);
            let refused = Rc::new(Cell::new(0));
            let looks = {
                let (refused, at) = (Rc::clone(&refused), at.clone());
                move || {
                    let read = snapshot.read(|db| db.scan(At::Newest, TREE, &everything(), false, usize::MAX));
                    assert_eq!(read.map(drop), Err(Error::Expired), "{at}: a snapshot from before");
                    let begun = other.read().map(drop);
                    assert!(matches!(begun, Err(Error::Poisoned | Error::Expired)), "{at}: a read begun: {begun:?}");
                    refused.set(refused.get() + 1);
                    (other, snapshot)
                }
            };
            by.made.set(0);
            by.at.set(call);
            by.kills.set(true);
            let left = Rc::new(RefCell::new(None));
            let (killing, keep) = (machine.clone(), Rc::clone(&left));
            *by.step.borrow_mut() = Some(Box::new(move || {
                *keep.borrow_mut() = Some(looks());
                if dies {
                    killing.kill(me);
                }
            }));
            let recovered = catch_unwind(AssertUnwindSafe(|| first.recover()));
            by.at.set(u64::MAX);
            let reached = by.ran.get();
            if reached && dies {
                assert!(!machine.is_alive(me), "{at}");
                drop(first);
                for (lock, of) in machine.held_by_the_dead() {
                    machine.let_go(lock, of);
                }
                died += 1;
            } else {
                assert!(matches!(recovered, Ok(Ok(_))), "{at}: {recovered:?}");
                stopped += usize::from(reached);
                assert_eq!(rows_of(&mut first), wanted, "{at}: the one that recovered");
            }
            // The one that was attached is still refused, or finishes what the dead one began.
            if let Some((mut other, mut snapshot)) = left.borrow_mut().take() {
                let read = snapshot.read(|db| db.scan(At::Newest, TREE, &everything(), false, usize::MAX));
                assert_eq!(read.map(drop), Err(Error::Expired), "{at}: a snapshot from before, after");
                drop(snapshot);
                let commits = other.transact(|db| db.put(TREE, &[99], b"late"));
                assert!(matches!(commits, Err(Error::Poisoned | Error::Expired)), "{at}: {commits:?}");
                match other.recover() {
                    Ok(_) => assert_eq!(rows_of(&mut other), wanted, "{at}: the one that finished it"),
                    Err(failed) => assert_eq!(failed, Error::Expired, "{at}"),
                }
            }
            let mut after = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
            assert_eq!(rows_of(&mut after), wanted, "{at}: one that attached after");
            after.transact(|db| db.put(TREE, &[77], b"on")).expect("it goes on");
            if !reached {
                break;
            }
        }
    }
    assert!(stopped > 100 && died > 100, "{stopped} stopped, {died} died");
}

// ---- A checkpointer that stalls or dies.

/// Runs a step at one call of the process's, if the process does not hold the writer lock there.
struct Stalls {
    made: Cell<u64>,
    at: Cell<u64>,
    held: Cell<bool>,
    /// Whether the step is a death, which comes whatever it holds.
    kills: Cell<bool>,
    /// Whether what it does is a checkpoint.
    checkpoints: Cell<bool>,
    ran: Cell<bool>,
    step: RefCell<Option<Box<dyn FnOnce()>>>,
}

impl Stalls {
    fn new() -> Rc<Stalls> {
        Rc::new(Stalls {
            made: Cell::new(0),
            at: Cell::new(u64::MAX),
            held: Cell::new(false),
            kills: Cell::new(false),
            checkpoints: Cell::new(false),
            ran: Cell::new(false),
            step: RefCell::default(),
        })
    }
}

impl Watcher for Stalls {
    fn before(&self, call: Call) {
        // What takes as long as a device does is done with the writer lock let go.
        assert!(call != Call::Sync || !self.held.get() || !self.checkpoints.get(), "a sync under the writer lock");
        let made = self.made.get();
        self.made.set(made + 1);
        if made == self.at.get() && (self.kills.get() || !self.held.get()) {
            self.ran.set(true);
            let step = self.step.borrow_mut().take();
            if let Some(step) = step {
                step();
            }
        }
    }

    fn after(&self, call: Call) {
        match call {
            Call::Lock(Lock::Writer, _) => self.held.set(true),
            Call::Unlock(Lock::Writer) => self.held.set(false),
            _ => {}
        }
    }
}

/// A checkpointer stopped at each call of its checkpoint in turn. Where it holds no writer lock, another commits
/// and checkpoints there, twice, and the one stopped goes on after and is answered; and where it dies, at any call
/// at all, another does. What is there after, of a recovery that must take the newest or the one before, is every
/// commit.
// holds: checkpoint.stalled-blocks-none
#[test]
fn a_checkpointer_that_stalls_or_dies_at_any_call_keeps_no_other_from_checkpointing() {
    let (mut stalled, mut died) = (0, 0);
    for dies in [false, true] {
        for call in 0.. {
            let machine = Machine::new();
            let by = Stalls::new();
            let watched = Watched { inner: machine.process(), by: Rc::clone(&by) as Rc<dyn Watcher> };
            let me = watched.inner.me();
            let mut first = Hold::make(watched, PAGE, WHICH, LEAST, 1).expect("it is made");
            for n in 0..4_u8 {
                first.transact(|db| db.put(TREE, &[n], &[n; 50])).expect("it is committed");
                if n == 1 {
                    first.checkpoint().expect("a checkpoint");
                }
            }
            let other = Rc::new(RefCell::new(Hold::open(machine.process(), WHICH, LEAST).expect("it joins")));
            let goes_on = {
                let other = Rc::clone(&other);
                move || {
                    let mut other = other.borrow_mut();
                    for n in 10..12_u8 {
                        let (seq, _) = other.transact(|db| db.put(TREE, &[n], &[n; 50])).expect("it is committed");
                        let taken = other.checkpoint();
                        assert_eq!(taken, Ok(Some(seq)), "call {call}: another's checkpoint");
                    }
                }
            };
            by.made.set(0);
            by.at.set(call);
            by.checkpoints.set(true);
            let reached = if dies {
                // It dies at the call, holding what it holds, which the system lets go of.
                let killing = machine.clone();
                *by.step.borrow_mut() = Some(Box::new(move || killing.kill(me)));
                by.kills.set(true);
                let answered = catch_unwind(AssertUnwindSafe(|| first.checkpoint()));
                let lives = machine.is_alive(me);
                if !lives {
                    assert!(answered.is_err(), "call {call}: a dead process was answered");
                    for (lock, of) in machine.held_by_the_dead() {
                        machine.let_go(lock, of);
                    }
                    goes_on();
                    died += 1;
                }
                // Past its last call, or at one where it holds the writer lock.
                !lives || by.made.get() > call
            } else {
                *by.step.borrow_mut() = Some(Box::new(goes_on));
                first.checkpoint().unwrap_or_else(|failed| panic!("call {call}: the one stalled: {failed:?}"));
                stalled += usize::from(by.ran.get());
                by.made.get() > call
            };
            let mut wanted: Rows = (0..4_u8).map(|n| (vec![n], vec![n; 50])).collect();
            if by.ran.get() && by.step.borrow().is_none() && (!dies || !machine.is_alive(me)) {
                wanted.extend((10..12_u8).map(|n| (vec![n], vec![n; 50])));
            }
            // And the power is lost: what was checkpointed is there.
            assert_eq!(rows_of(&mut other.borrow_mut()), wanted, "call {call}");
            other.borrow_mut().sync().expect("it is synced");
            by.at.set(u64::MAX);
            drop(first);
            drop(other);
            machine.restart(call);
            let mut after = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
            assert_eq!(rows_of(&mut after), wanted, "call {call}, after the power was lost");
            if !reached {
                break;
            }
        }
    }
    assert!(stalled > 10 && died > 100, "{stalled} stalled, {died} died");
}

// ---- Holders of what a writer would reuse.

/// How many pages of the data file a process has written: by bytes, since a run of pages is one call.
#[derive(Default)]
struct Pages(Cell<u64>);

impl Watcher for Pages {
    fn writes(&self, data: bool, len: usize) {
        if data {
            self.0.set(self.0.get() + (len as u64).div_ceil(u64::from(PAGE)));
        }
    }
}

fn key(n: u64) -> Vec<u8> {
    format!("k{n:03}").into_bytes()
}

/// Readers in several processes hold snapshots taken at many commits, each through several slots, so that each is
/// read at several later times by a tree that has read nothing of it yet; some of their processes die, and their
/// slots hold nothing from then. A writer changes the rows they read, checkpoints, and reuses what it may. Every
/// snapshot is read as it was. Then the newest checkpoint is damaged, and what a recovery gives from the one before
/// it, whose pages are held too, is every commit.
// holds: reclaim.no-reuse-under-holder
#[test]
fn no_page_that_a_snapshot_or_a_kept_checkpoint_reads_is_reused() {
    let (mut read, mut held_long, mut fell_back, mut reused) = (0, 0, 0, 0);
    for seed in 0..40 {
        let mut drawn = Drawn::new(seed);
        let machine = Machine::new();
        machine.draw_from(seed);
        let by = Rc::new(Pages::default());
        let watched = Watched { inner: machine.process(), by: Rc::clone(&by) as Rc<dyn Watcher> };
        let mut writer = Hold::make(watched, PAGE, WHICH, LEAST, 1).expect("it is made");
        // A lease no reader outlives: a snapshot is kept for as long as it is held.
        writer.set_lease(u64::MAX / 4);
        let mut rows = Rows::new();
        writer
            .transact(|db| {
                for n in 0..300 {
                    db.put(TREE, &key(n), &[b'f'; 60])?;
                    rows.insert(key(n), vec![b'f'; 60]);
                }
                Ok(())
            })
            .expect("it is committed");
        let mut readers: Vec<Hold<Process>> =
            (0..3).map(|_| Hold::open(machine.process(), WHICH, LEAST).expect("it joins")).collect();
        // Each snapshot: what it was of, when, and the slots that hold it.
        let mut snapshots: Vec<(Rows, u32, u64, Vec<Reader<Process>>)> = Vec::new();
        let mut root = None;
        for step in 0..260_u32 {
            let at = format!("seed {seed}, step {step}");
            match drawn.below(10) {
                0..=3 => {
                    let mut changes: Vec<(Vec<u8>, Option<Vec<u8>>)> = Vec::new();
                    for _ in 0..1 + drawn.below(20) {
                        let k = key(drawn.below(300));
                        if drawn.once_in(5) {
                            changes.push((k, None));
                        } else {
                            // Now and then a value of several pages, so that runs of pages are freed and taken.
                            let len = if drawn.once_in(6) { 5_000 + drawn.below(9_000) } else { 1 + drawn.below(80) };
                            changes.push((k, Some(vec![b'a' + drawn.below(26) as u8; len as usize])));
                        }
                    }
                    writer
                        .transact(|db| {
                            for (k, value) in &changes {
                                match value {
                                    Some(value) => drop(db.put(TREE, k, value)?),
                                    None => drop(db.delete(TREE, k)?),
                                }
                            }
                            Ok(())
                        })
                        .expect("it is committed");
                    for (k, value) in changes {
                        match value {
                            Some(value) => drop(rows.insert(k, value)),
                            None => drop(rows.remove(&k)),
                        }
                    }
                }
                4..=5 => {
                    if writer.checkpoint().expect("a checkpoint").is_some() {
                        let lock = writer.lock_file();
                        root = (lock.checkpoints().1 != Seq::NONE)
                            .then(|| lock.root().map(|(page, _)| page.get()))
                            .flatten();
                    }
                }
                6 => {
                    let which = drawn.below(readers.len() as u64) as usize;
                    let hold = &mut readers[which];
                    let slots = (0..3).map(|_| hold.read().expect("a snapshot")).collect();
                    let me = hold.system().me();
                    snapshots.push((rows.clone(), step, me, slots));
                }
                7 if !snapshots.is_empty() => {
                    let which = drawn.below(snapshots.len() as u64) as usize;
                    drop(snapshots.swap_remove(which));
                }
                // A process dies, what it read gone with it.
                8 if drawn.once_in(8) => {
                    let which = drawn.below(readers.len() as u64) as usize;
                    let mut hold = std::mem::replace(
                        &mut readers[which],
                        Hold::open(machine.process(), WHICH, LEAST).expect("it joins"),
                    );
                    let me = hold.system().me();
                    let (gone, kept): (Vec<_>, Vec<_>) =
                        std::mem::take(&mut snapshots).into_iter().partition(|(_, _, of, _)| *of == me);
                    snapshots = kept;
                    machine.kill(me);
                    machine.bury(me);
                    drop((gone, hold));
                    for (lock, of) in machine.held_by_the_dead() {
                        machine.let_go(lock, of);
                    }
                }
                _ if !snapshots.is_empty() => {
                    let which = drawn.below(snapshots.len() as u64) as usize;
                    let (left, taken, _, slots) = &mut snapshots[which];
                    let mut snapshot = slots.pop().expect("a snapshot has a slot");
                    let found = snapshot
                        .read(|db| db.scan(At::Newest, TREE, &everything(), false, usize::MAX))
                        .unwrap_or_else(|failed| panic!("{at}: a snapshot of step {taken}: {failed:?}"));
                    let found: Rows = found.into_iter().collect();
                    assert!(found == *left, "{at}: a snapshot of step {taken} is not as it was");
                    read += 1;
                    held_long += usize::from(step - *taken > 25);
                    if slots.is_empty() {
                        snapshots.swap_remove(which);
                    }
                }
                _ => {}
            }
        }
        // Pages were reused, or this is a check of nothing: far more was written than the file has.
        let pages = machine.bytes(Name::Data).expect("there is data").len() as u64 / u64::from(PAGE);
        reused += usize::from(by.0.get() > 2 * pages);
        drop(snapshots);
        let me = writer.system().me();
        drop(writer);
        machine.kill(me);
        for mut hold in readers {
            let me = hold.system().me();
            drop(hold);
            machine.kill(me);
        }
        for (lock, of) in machine.held_by_the_dead() {
            machine.let_go(lock, of);
        }
        if let Some(root) = root {
            let mut process = machine.process();
            let mut data = process.data().expect("there is data");
            data.write(root * u64::from(PAGE) + 64, &[0x5A; 32]).expect("it is written");
            let me = process.me();
            drop(process);
            machine.kill(me);
            fell_back += 1;
        }
        let mut after = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
        assert!(rows_of(&mut after) == rows, "seed {seed}: what a recovery gives is not every commit");
    }
    assert!(read > 600 && held_long > 100 && fell_back > 20 && reused > 12, "{read} {held_long} {fell_back} {reused}");
}

/// A writer dies at each call of a commit, and the process that finishes it for it is one that has just joined: it
/// keeps what a snapshot and the kept checkpoints read, as a process that has written before does.
// holds: reclaim.no-reuse-under-holder
#[test]
fn a_commit_finished_for_a_dead_writer_by_a_process_that_just_joined_reuses_nothing_held() {
    let (mut finished, mut dropped) = (0, 0);
    for call in 0.. {
        let machine = Machine::new();
        let by = Stalls::new();
        let watched = Watched { inner: machine.process(), by: Rc::clone(&by) as Rc<dyn Watcher> };
        let mut writer = Hold::make(watched, PAGE, WHICH, LEAST, 1).expect("it is made");
        let mut reading = Hold::open(machine.process(), WHICH, LEAST).expect("it joins");
        let mut write = |byte: u8| {
            writer
                .transact(|db| {
                    for n in 0..200 {
                        db.put(TREE, &key(n), &[byte; 60])?;
                    }
                    Ok(())
                })
                .map(drop)
        };
        write(b'a').expect("it is committed");
        let mut snapshots: Vec<Reader<Process>> = (0..3).map(|_| reading.read().expect("a snapshot")).collect();
        // Many commits, each of which rewrites every row: what the snapshot reads is freed by the next, and waits.
        for byte in b'b'..b'f' {
            write(byte).expect("it is committed");
        }
        // It dies in one more.
        let killing = machine.clone();
        let me = writer.system().inner.me();
        by.kills.set(true);
        *by.step.borrow_mut() = Some(Box::new(move || killing.kill(me)));
        by.made.set(0);
        by.at.set(call);
        let answered = catch_unwind(AssertUnwindSafe(|| {
            writer.transact(|db| {
                for n in 0..200 {
                    db.put(TREE, &key(n), b"last")?;
                }
                Ok(())
            })
        }));
        by.at.set(u64::MAX);
        if machine.is_alive(me) {
            assert!(matches!(answered, Ok(Ok(_))), "call {call}");
            break;
        }
        drop(writer);
        for (lock, of) in machine.held_by_the_dead() {
            machine.let_go(lock, of);
        }
        let mut joined = Hold::open(machine.process(), WHICH, LEAST).expect("it joins");
        let rows = rows_of(&mut joined);
        if rows[&key(0)] == b"last" {
            finished += 1;
        } else {
            dropped += 1;
        }
        // It writes on, taking whatever it holds to be free, and the snapshot is as it was after each.
        for (byte, snapshot) in (b'n'..).zip(&mut snapshots) {
            let found = snapshot
                .read(|db| db.scan(At::Newest, TREE, &everything(), false, usize::MAX))
                .unwrap_or_else(|failed| panic!("call {call}: {failed:?}"));
            assert_eq!(found.len(), 200, "call {call}");
            assert!(found.iter().all(|(_, value)| **value == [b'a'; 60]), "call {call}: the snapshot was written over");
            joined
                .transact(|db| {
                    for n in 0..200 {
                        db.put(TREE, &key(n), &[byte; 60])?;
                    }
                    Ok(())
                })
                .expect("it is committed");
        }
    }
    assert!(finished > 5 && dropped > 20, "{finished} finished, {dropped} dropped");
}

/// A process that joined before another moved into segments after it syncs and checkpoints what that one
/// committed there, which it appends again, having no descriptor of them from before they were written.
// holds: commit.durable-after-sync
#[test]
fn a_process_that_joined_before_a_segment_was_made_makes_durable_what_is_in_it() {
    for checkpoints in [false, true] {
        let machine = Machine::new();
        let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        writer.transact(|db| db.put(TREE, &[0], &[0; 10])).expect("it is committed");
        let mut joined = Hold::open(machine.process(), WHICH, LEAST).expect("it joins");
        let mut last = Seq::NONE;
        for n in 1..12_u8 {
            (last, _) = writer.transact(|db| db.put(TREE, &[n], &vec![n; 300 << 10])).expect("it is committed");
        }
        assert!(writer.journal().tail().segment > 1, "it moved into segments after");
        if checkpoints {
            assert_eq!(joined.checkpoint(), Ok(Some(last)));
        } else {
            assert_eq!(joined.sync(), Ok(last));
        }
        let wanted = rows_of(&mut joined);
        drop((writer, joined));
        machine.restart(7);
        let mut after = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
        assert!(rows_of(&mut after) == wanted, "what was answered durable is there");
    }
}

/// A process joins a session whose epoch is not begun, since the one that recovered it has written nothing: it
/// answers a number of an epoch before as the one that recovered does, and never against the durable number, once a
/// sync by the one that recovered has begun the epoch and made durable where the epochs before ended.
///
/// And where the session before went idle vouching for what it made durable (D2c), and the record that vouches is kept
/// by the power going, which it need not be, not being synced: the recovery publishes that durable number, of the
/// later epoch, whose epoch record says where the one lost from ended, and both answer it lost at once, before any
/// sync. Where the power took the record, it is as if there had been none.
// holds: durable.answered-by-its-epoch
#[test]
fn a_process_that_joins_before_the_epoch_is_begun_answers_a_number_by_its_own_epoch() {
    // Asked without the vouch, with it and it kept, and with it and it lost to the power going.
    let mut asked = [0; 3];
    for vouched in [false, true] {
        for seed in 0..32 {
            let machine = Machine::new();
            let mut made = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
            made.transact(|db| db.put(TREE, &[0], b"kept")).expect("it is committed");
            made.sync().expect("it is synced");
            let (lost, _) = made.transact(|db| db.put(TREE, &[1], b"lost")).expect("it is committed");
            drop(made);
            machine.restart(seed);
            let mut next = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
            if next.lock_file().committed() >= lost {
                continue;
            }
            // Another session after it, durable, so that the durable number is of a later epoch than the one lost.
            // Without the vouch, its sync finds a write of another process's holding the lock and leaves the record
            // that would vouch for it to that write, and both end first: so the recovery publishes durable what the
            // session's last commit carries, which is of the epoch lost, and nothing believes where that epoch ended.
            let (after, _) = next.transact(|db| db.put(TREE, &[2], b"after")).expect("it is committed");
            let writing = if vouched {
                None
            } else {
                let mut writing = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
                writing.begin().expect("a write is open");
                Some(writing)
            };
            next.sync().expect("it is synced");
            assert_eq!(next.vouched(), u64::from(vouched), "seed {seed}: vouched {vouched}");
            drop((next, writing));
            machine.restart(seed);
            let mut recovered = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
            // It joins with the session's own epoch not begun: nothing has written or synced.
            let mut joined = Hold::open(machine.process(), WHICH, LEAST).expect("it joins");
            assert!(joined.lock_file().pending_epoch().is_some(), "seed {seed}: the epoch is begun");
            // Without the vouch nothing believes where the epoch lost from ended until the commit that says so is
            // durable; with it kept, the durable number published is the later epoch's, and says so already.
            let kept = recovered.lock_file().durable() >= after;
            assert!(vouched || !kept, "seed {seed}: durable as far as {after:?} with nothing to vouch for it");
            let before = if kept { Durability::Lost } else { Durability::NotYet };
            assert_eq!(recovered.durable(lost), Ok(before), "seed {seed}: the one that recovered, before");
            assert_eq!(joined.durable(lost), Ok(before), "seed {seed}: the one that joined, before");
            // The sync begins it, and the commit that says where the epoch lost from ended is durable.
            recovered.sync().expect("it is synced");
            assert_eq!(joined.lock_file().pending_epoch(), None, "seed {seed}: the sync began the epoch");
            assert_eq!(recovered.durable(lost), Ok(Durability::Lost), "seed {seed}: the one that recovered");
            assert_eq!(joined.durable(lost), Ok(Durability::Lost), "seed {seed}: the one that joined");
            asked[if kept { 2 } else { usize::from(vouched) }] += 1;
        }
    }
    assert!(asked[0] > 4 && asked[2] > 4, "{asked:?}");
    assert!(asked[1] > 0, "the power took the record that vouches at no seed: {asked:?}");
}

/// What a run of sessions held: each number a commit was answered with, the key it alone put, and whether it was
/// answered durable before the power went.
struct Held {
    numbers: Vec<(Seq, u16, bool)>,
}

/// Sessions one after another, each of commits and syncs drawn, ended by the power going, and some opened and synced
/// and the power gone again before anything is written. Every number held, of any epoch before, is then answered
/// durable or lost by syncs alone, by the process that recovered or by one that joined: one sync begins the session's
/// epoch, and nothing of anybody's is committed but the epoch's own commit. Durable is the commit in the history, and
/// one answered durable before is not lost.
fn answered_by_syncs_alone(seed: u64, asked: &mut [u64; 3]) {
    let mut drawn = Drawn::new(seed);
    let machine = Machine::new();
    let mut held = Held { numbers: Vec::new() };
    let mut key = 0_u16;
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    for session in 0..1 + drawn.below(3) {
        // Recovered, synced and the power gone, with nothing written: the epoch begun and nothing after it.
        if session > 0 && drawn.once_in(4) {
            hold.sync().expect("it is synced");
            drop(hold);
            machine.restart(drawn.number());
            hold = Hold::open(machine.process(), WHICH, LEAST).expect("it recovers");
        }
        for _ in 0..drawn.below(5) {
            key += 1;
            let (seq, _) = hold.transact(|db| db.put(TREE, &key.to_be_bytes(), b"v")).expect("it is committed");
            held.numbers.push((seq, key, false));
            if drawn.once_in(3) {
                hold.sync().expect("it is synced");
            }
        }
        for (seq, _, durable) in &mut held.numbers {
            *durable = *durable || hold.durable(*seq) == Ok(Durability::Durable);
        }
        // The power gone: what was not synced is undone, and the next opening recovers what was.
        drop(hold);
        machine.restart(drawn.number());
        hold = Hold::open(machine.process(), WHICH, LEAST).expect("it recovers");
        hold.catch_up().expect("it follows");
    }
    let mut joined = drawn.once_in(2).then(|| Hold::open(machine.process(), WHICH, LEAST).expect("it joins"));
    let rows = rows_of(&mut hold);
    let pending = hold.lock_file().pending_epoch();
    let before = hold.lock_file().committed();
    let asker = joined.as_mut().unwrap_or(&mut hold);
    let mut syncs = 0;
    for &(seq, key, durable) in &held.numbers {
        let mut answer = asker.durable(seq).expect("it is answered");
        while answer == Durability::NotYet {
            assert!(syncs < 1, "seed {seed}: {seq:?} not yet answered after a sync");
            asker.sync().expect("it is synced");
            syncs += 1;
            answer = asker.durable(seq).expect("it is answered");
        }
        let there = rows.contains_key(key.to_be_bytes().as_slice());
        assert_eq!(answer == Durability::Durable, there, "seed {seed}: {seq:?} answered {answer:?}");
        assert!(!durable || there, "seed {seed}: {seq:?} was answered durable and is lost");
        asked[usize::from(there)] += 1;
    }
    asked[2] += syncs;
    // Nothing committed but the epoch's own commit, if the syncs began it.
    let after = asker.lock_file().committed();
    match pending {
        Some(epoch) if syncs > 0 => assert_eq!(after, Seq::new(epoch, 1), "seed {seed}: the epoch's commit alone"),
        _ => assert_eq!(after, before, "seed {seed}: nothing committed"),
    }
    assert!(rows_of(asker) == rows, "seed {seed}: no row moved");
}

/// A number held through recoveries is answered, durable or lost, by syncs alone, with nothing committed after it.
// holds: durable.answered-by-a-sync
#[test]
fn a_number_held_through_recoveries_is_answered_by_one_sync_with_nothing_committed() {
    let mut asked = [0; 3];
    for seed in 0..400 {
        answered_by_syncs_alone(seed, &mut asked);
    }
    let [lost, kept, syncs] = asked;
    assert!(lost > 100 && kept > 100 && syncs > 50, "{lost} lost, {kept} kept, {syncs} syncs");
}

/// Sessions one after another, ended by the power going, and then a commit of the session's own, not synced. Every
/// number held of an epoch before is then asked as the door's `wait_durable` asks it: the answer, and where it is not
/// yet, the asker's own sync to that number, and the answer again. With nobody else syncing, the first sync to the
/// number answers it, durable or lost: what answers a number of an epoch before is the commit that begins the epoch
/// after (`Hold::durable`), and a sync to the number syncs to that commit, though the durable number is past the
/// number asked of. The asker is the process that recovered, which committed, or one that joined, which did not.
fn answered_by_its_own_sync(seed: u64, asked: &mut [u64; 3]) {
    let mut drawn = Drawn::new(seed);
    let machine = Machine::new();
    let mut held: Vec<(Seq, u16)> = Vec::new();
    let mut key = 0_u16;
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    for _ in 0..1 + drawn.below(3) {
        for _ in 0..1 + drawn.below(4) {
            key += 1;
            let (seq, _) = hold.transact(|db| db.put(TREE, &key.to_be_bytes(), b"v")).expect("it is committed");
            held.push((seq, key));
            if drawn.once_in(3) {
                hold.sync().expect("it is synced");
            }
        }
        drop(hold);
        machine.restart(drawn.number());
        hold = Hold::open(machine.process(), WHICH, LEAST).expect("it recovers");
        hold.catch_up().expect("it follows");
    }
    // A commit of this session's own, not synced: the epoch begun, and its commit not durable.
    key += 1;
    let (newest, _) = hold.transact(|db| db.put(TREE, &key.to_be_bytes(), b"v")).expect("it is committed");
    let rows = rows_of(&mut hold);
    let mut joined = drawn.once_in(2).then(|| Hold::open(machine.process(), WHICH, LEAST).expect("it joins"));
    let asker = joined.as_mut().unwrap_or(&mut hold);
    for &(seq, key) in &held {
        assert!(seq.epoch() < newest.epoch(), "seed {seed}: {seq:?} is of an epoch before {newest:?}");
        let mut answer = asker.durable(seq).expect("it is answered");
        if answer == Durability::NotYet {
            asker.sync_to(seq).expect("it is synced");
            asked[2] += 1;
            answer = asker.durable(seq).expect("it is answered");
        }
        assert_ne!(
            answer,
            Durability::NotYet,
            "seed {seed}: {seq:?} not answered after its own sync, {newest:?} committed"
        );
        let there = rows.contains_key(key.to_be_bytes().as_slice());
        assert_eq!(answer == Durability::Durable, there, "seed {seed}: {seq:?} answered {answer:?}");
        asked[usize::from(there)] += 1;
    }
}

/// A number held through recoveries is answered by its asker's own sync to it, durable or lost, where the session has
/// committed since and synced nothing.
// holds: durable.answered-by-a-sync
#[test]
fn a_number_of_an_epoch_before_is_answered_by_the_askers_own_sync_after_a_commit_not_synced() {
    let mut asked = [0; 3];
    for seed in 0..400 {
        answered_by_its_own_sync(seed, &mut asked);
    }
    let [lost, kept, syncs] = asked;
    assert!(lost > 100 && kept > 100 && syncs > 50, "{lost} lost, {kept} kept, {syncs} syncs");
}

// ---- What a process vouches for.

/// A process that writes across segments, and one that follows it as it goes, each sync what they vouch for, and
/// append nothing again: a descriptor that was open before a record was written is one its sync is told of.
#[test]
fn a_process_that_vouches_for_what_it_syncs_appends_nothing_again() {
    let machine = Machine::new();
    let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    writer.transact(|db| db.put(TREE, &[0], &[0; 10])).expect("it is committed");
    let mut other = Hold::open(machine.process(), WHICH, LEAST).expect("it joins");
    for n in 1..10_u8 {
        writer.transact(|db| db.put(TREE, &[n], &vec![n; 300 << 10])).expect("it is committed");
        if n % 2 == 0 {
            writer.sync().expect("it is synced");
        }
    }
    assert!(writer.journal().tail().segment > 1);
    assert_eq!(writer.journal().appended_again(), 0, "the writer vouches for all it wrote");
    // The other is behind, and appends again what it cannot vouch for, once: what it has appended it vouches for.
    writer.transact(|db| db.put(TREE, &[20], b"more")).expect("it is committed");
    other.sync().expect("it is synced");
    let again = other.journal().appended_again();
    writer.transact(|db| db.put(TREE, &[21], b"more")).expect("it is committed");
    other.sync().expect("it is synced");
    writer.transact(|db| db.put(TREE, &[22], b"more")).expect("it is committed");
    other.sync().expect("it is synced");
    assert!(again <= 1, "{again}");
    assert_eq!(other.journal().appended_again(), again, "it vouches for what was written since it opened it");
}

/// A process commits and dies before it syncs, and the system fails to write back what it wrote, which is told to
/// nobody that lives: every other opened the journal, or that segment of it, after. A sync of theirs is not
/// believed: what it makes durable is there after the power is lost, whether the system has let the records go by
/// then or not. The records are in one segment, or end in one the other process had never opened.
// holds: sync.failed-is-not-believed
// holds: commit.durable-after-sync
#[test]
fn a_write_back_that_fails_and_is_told_to_nobody_living_is_not_believed() {
    let (mut durable, mut refused) = (0, 0);
    for large in [false, true] {
        for joins_before in [false, true] {
            for evicts in [false, true] {
                for seed in 0..8 {
                    let at = format!("large {large}, before {joins_before}, evicted {evicts}, seed {seed}");
                    let machine = Machine::new();
                    machine.draw_from(seed);
                    let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
                    writer.transact(|db| db.put(TREE, &[0], &[0; 10])).expect("it is committed");
                    // One that is there throughout, so that the session is not recovered, and does nothing.
                    let idle = Hold::open(machine.process(), WHICH, LEAST).expect("it joins");
                    let mut other = None;
                    if joins_before {
                        // It follows, and what is before is durable: it vouches for the segment it has, and has none
                        // of those made after.
                        writer.sync().expect("it is synced");
                        other = Some(Hold::open(machine.process(), WHICH, LEAST).expect("it joins"));
                    }
                    if let Some(other) = &mut other {
                        other.catch_up().expect("it follows");
                    }
                    let mut last = Seq::NONE;
                    for n in 1..6_u8 {
                        let len = if large { 300 << 10 } else { 10 };
                        (last, _) = writer.transact(|db| db.put(TREE, &[n], &vec![n; len])).expect("it is committed");
                    }
                    let segment = writer.journal().tail().segment;
                    // Joined before and the record in the segment it had open: it is told, and that is the other check.
                    if joins_before && !large {
                        break;
                    }
                    machine.write_back_fails(Name::Segment(segment));
                    let me = writer.system().me();
                    machine.kill(me);
                    drop(writer);
                    for (lock, of) in machine.held_by_the_dead() {
                        machine.let_go(lock, of);
                    }
                    let mut other =
                        other.unwrap_or_else(|| Hold::open(machine.process(), WHICH, LEAST).expect("it joins"));
                    if evicts {
                        machine.evict(Name::Segment(segment));
                    }
                    match other.sync() {
                        Ok(seq) => {
                            assert_eq!(seq, last, "{at}");
                            durable += 1;
                            machine.evict(Name::Segment(segment));
                            drop((other, idle));
                            machine.restart(seed);
                            let mut after = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
                            assert_eq!(rows_of(&mut after).len(), 6, "{at}: what was answered durable is there");
                            continue;
                        }
                        Err(_) => assert!(other.lock_file().generation().poisoned, "{at}"),
                    }
                    refused += 1;
                    let seq = other.recover().expect("it is recovered");
                    assert!(other.lock_file().durable() >= seq, "{at}");
                    let wanted = rows_of(&mut other);
                    drop((other, idle));
                    machine.evict(Name::Segment(segment));
                    machine.restart(seed);
                    let mut after = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
                    assert_eq!(rows_of(&mut after), wanted, "{at}: what the recovery answered durable is there");
                }
            }
        }
    }
    assert!(durable > 10 && refused > 5, "{durable} {refused}");
}

/// What a process has appended again it vouches for from then, before any sync of it: the next sync of it is told of
/// its failing, and it is not appended again for nothing.
#[test]
fn what_a_process_has_appended_again_it_vouches_for() {
    let machine = Machine::new();
    let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let from = writer.journal().tail();
    for n in 1..8_u8 {
        writer.transact(|db| db.put(TREE, &[n], &vec![n; 300 << 10])).expect("it is committed");
    }
    let to = writer.journal().tail();
    let mut process = machine.process();
    let mut journal = Journal::open(&mut process, WHICH, LEAST).expect("it is found");
    assert!(!journal.vouches(from.segment, to.segment, Seq::NONE));
    journal.append_again(&mut process, from, to, Seq::NONE).expect("it is appended again");
    assert!(journal.vouches(from.segment, to.segment, Seq::NONE));
    assert_eq!(journal.appended_again(), 1);
}

/// Every key with one value.
fn fill<F: hardwood_kernel::system::File>(db: &mut tree::Db<F>, value: &[u8]) -> Result<(), tree::Error> {
    for n in 0..ROWS_IN {
        db.put(TREE, &key(n), value)?;
    }
    Ok(())
}

const ROWS_IN: u64 = 120;

/// A reader begins at each call of another process's commit in turn, whatever that process holds there: the first
/// write of a session nobody has written in, which makes its epoch's commit and its own; one by a process that
/// finishes a dead writer's commit first, dead at each of some calls; and an ordinary one. With checkpoints taken
/// and with none. However much is written after, each snapshot is read as the commit it says it is of left it.
// holds: reclaim.no-reuse-under-holder
#[test]
fn a_reader_that_begins_at_any_call_of_a_commit_reads_the_commit_it_says() {
    let (mut begun, mut refused, mut mended) = (0, 0, 0);
    // Ordinary, the first of a session, and after a writer that died at one of these calls from its last.
    for after in [None, Some(None), Some(Some(2_u64)), Some(Some(6)), Some(Some(12)), Some(Some(25))] {
        for checkpointed in [false, true] {
            let mut calls = 0;
            for call in 0.. {
                let at = format!("after {after:?}, checkpointed {checkpointed}, call {call}");
                let machine = Machine::new();
                let mut left: BTreeMap<Seq, u8> = BTreeMap::new();
                let by = Stalls::new();
                let watched = Watched { inner: machine.process(), by: Rc::clone(&by) as Rc<dyn Watcher> };
                // Two sessions before it, so that the epochs tree has a row, whose page the next epoch's commit stops
                // using.
                let mut before = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
                before.transact(|db| fill(db, &[b'_'; 60])).expect("it is committed");
                let me = before.system().me();
                drop(before);
                machine.kill(me);
                for (lock, of) in machine.held_by_the_dead() {
                    machine.let_go(lock, of);
                }
                let mut first = Hold::open(watched, WHICH, LEAST).expect("it opens");
                for value in b'a'..b'e' {
                    let before = by.made.get();
                    let (seq, ()) = first.transact(|db| fill(db, &[value; 60])).expect("it is committed");
                    calls = by.made.get() - before;
                    left.insert(seq, value);
                    if checkpointed && value < b'd' {
                        first.checkpoint().expect("a checkpoint");
                    }
                }
                let mut reads = None;
                if let Some(dies) = after {
                    let me = first.system().inner.me();
                    if let Some(from_the_last) = dies {
                        reads = Some(Hold::open(machine.process(), WHICH, LEAST).expect("it joins"));
                        let killing = machine.clone();
                        by.kills.set(true);
                        *by.step.borrow_mut() = Some(Box::new(move || killing.kill(me)));
                        by.made.set(0);
                        by.at.set(calls.saturating_sub(from_the_last));
                        let _ = catch_unwind(AssertUnwindSafe(|| first.transact(|db| fill(db, &[b'e'; 60]))));
                        by.at.set(u64::MAX);
                    } else {
                        machine.kill(me);
                    }
                    assert!(!machine.is_alive(me), "{at}: it did not die");
                    drop(first);
                    for (lock, of) in machine.held_by_the_dead() {
                        machine.let_go(lock, of);
                    }
                } else {
                    drop(first);
                }
                let mut reads = match reads {
                    Some(reads) => reads,
                    None if after.is_none() => Hold::open(machine.process(), WHICH, LEAST).expect("it joins"),
                    // The session nobody has written in: this one recovers it.
                    None => Hold::open(machine.process(), WHICH, LEAST).expect("it recovers"),
                };
                let by = Stalls::new();
                let watched = Watched { inner: machine.process(), by: Rc::clone(&by) as Rc<dyn Watcher> };
                let mut writes = Hold::open(watched, WHICH, LEAST).expect("it joins");
                let held = Rc::new(RefCell::new(None));
                let keep = Rc::clone(&held);
                by.kills.set(true);
                by.made.set(0);
                by.at.set(call);
                *by.step.borrow_mut() = Some(Box::new(move || {
                    let snapshot = reads.read();
                    *keep.borrow_mut() = Some((reads, snapshot));
                }));
                // It writes many pages, so that it takes whatever is free.
                let wrote = writes.transact(|db| fill(db, &[b'f'; 1_200]));
                let (seq, ()) = wrote.unwrap_or_else(|failed| panic!("{at}: {failed:?}"));
                let ran = by.ran.get();
                by.at.set(u64::MAX);
                let dead_was_made = left.insert(seq, b'f').is_none() && after.is_some_and(|dies| dies.is_some());
                // Written on and on, so that whatever is free is taken.
                for value in b'g'..b'k' {
                    let (seq, ()) = writes.transact(|db| fill(db, &[value; 60])).expect("it is committed");
                    left.insert(seq, value);
                }
                if let Some((_reads, snapshot)) = held.borrow_mut().take() {
                    match snapshot {
                        Ok(mut snapshot) => {
                            begun += 1;
                            let of = snapshot.seq();
                            let found = snapshot
                                .read(|db| db.scan(At::Newest, TREE, &everything(), false, usize::MAX))
                                .unwrap_or_else(|failed| panic!("{at}: a snapshot of {of:?}: {failed:?}"));
                            assert_eq!(found.len() as u64, ROWS_IN, "{at}: {of:?}");
                            let ends = snapshot
                                .read(|db| db.ends(At::Newest))
                                .unwrap_or_else(|failed| panic!("{at}: the epochs as of {of:?}: {failed:?}"));
                            let ended: Vec<u32> = ends.iter().map(|(epoch, _, _)| *epoch).collect();
                            let wanted: Vec<u32> = (1..of.epoch()).collect();
                            assert_eq!(ended, wanted, "{at}: the epochs as of {of:?}");
                            // The dead writer's is `e`, and an epoch's own commit leaves what was before it.
                            let value = left.get(&of).copied();
                            let first = found[0].1[0];
                            assert!(
                                found.iter().all(|(_, read)| read.iter().all(|byte| *byte == first)),
                                "{at}: of two commits"
                            );
                            match value {
                                Some(value) => assert_eq!(first, value, "{at}: {of:?}"),
                                None => {
                                    assert!(first == b'd' || first == b'e', "{at}: {of:?} left {first}");
                                    mended += u64::from(first == b'e' && dead_was_made);
                                }
                            }
                        }
                        Err(_) => refused += 1,
                    }
                }
                if !ran {
                    break;
                }
            }
        }
    }
    assert!(begun > 600 && mended > 20, "{begun} begun, {refused} refused, {mended} of a dead writer's");
    assert_eq!(refused, 0, "a reader is refused by nothing a writer does within its lease");
}

/// A writer moves into segments another process has no descriptor of, commits there, and dies at each call of one
/// commit more; the system fails to write back what it wrote there, which is told to nobody living. The other
/// finishes what it left, opening those segments as it does, and syncs. It vouches for nothing that was written
/// before it opened them: what it answers durable is there after the power is lost.
// holds: sync.failed-is-not-believed
#[test]
fn a_process_that_finishes_a_dead_writers_commit_vouches_for_nothing_written_before_it_opened() {
    let (mut durable, mut refused, mut mended) = (0, 0, 0);
    for call in 0.. {
        let at = format!("call {call}");
        let machine = Machine::new();
        machine.draw_from(call);
        let by = Stalls::new();
        let watched = Watched { inner: machine.process(), by: Rc::clone(&by) as Rc<dyn Watcher> };
        let mut writer = Hold::make(watched, PAGE, WHICH, LEAST, 1).expect("it is made");
        writer.transact(|db| db.put(TREE, &[0], &[0; 10])).expect("it is committed");
        writer.sync().expect("it is synced");
        let mut other = Hold::open(machine.process(), WHICH, LEAST).expect("it joins");
        other.catch_up().expect("it follows");
        for n in 1..6_u8 {
            writer.transact(|db| db.put(TREE, &[n], &vec![n; 300 << 10])).expect("it is committed");
        }
        // Small ones, in the segment the tail is in, whose sync is the one nobody is told of.
        for n in 6..9_u8 {
            writer.transact(|db| db.put(TREE, &[n], &[n; 10])).expect("it is committed");
        }
        let segment = writer.journal().tail().segment;
        assert!(segment > other.journal().tail().segment);
        let me = writer.system().inner.me();
        let killing = machine.clone();
        by.kills.set(true);
        *by.step.borrow_mut() = Some(Box::new(move || killing.kill(me)));
        by.made.set(0);
        by.at.set(call);
        let answered = catch_unwind(AssertUnwindSafe(|| writer.transact(|db| db.put(TREE, &[9], &[9; 10]))));
        by.at.set(u64::MAX);
        if machine.is_alive(me) {
            assert!(matches!(answered, Ok(Ok(_))), "{at}");
            break;
        }
        drop(writer);
        for (lock, of) in machine.held_by_the_dead() {
            machine.let_go(lock, of);
        }
        machine.write_back_fails(Name::Segment(segment));
        mended += u64::from(other.lock_file().state().in_progress);
        match other.sync() {
            Ok(_) => {
                durable += 1;
                let wanted = rows_of(&mut other);
                drop(other);
                machine.evict(Name::Segment(segment));
                machine.restart(call);
                let mut after = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
                assert!(
                    rows_of(&mut after) == wanted,
                    "{at}: {} rows were answered durable, and fewer are there",
                    wanted.len()
                );
            }
            Err(_) => {
                assert!(other.lock_file().generation().poisoned, "{at}");
                refused += 1;
            }
        }
    }
    assert!(durable + refused > 30 && mended > 10, "{durable} durable, {refused} refused, {mended} mended");
}

/// A process writes pages and dies before it syncs them; the system fails to write them back and tells nobody
/// living, one idle process being there throughout. Another, which opened the data file since, commits and takes
/// checkpoints, until the journal that had the pages is trimmed. What was answered durable is there after the pages
/// are let go of and the power is lost, however many checkpoints were taken and whichever commits came between.
// holds: checkpoint.vouches-for-its-pages
#[test]
fn a_checkpoint_rests_on_no_page_whose_write_back_failed_and_was_told_to_nobody_living() {
    let mut taken = 0;
    for seed in 0..60 {
        let mut drawn = Drawn::new(seed);
        let machine = Machine::new();
        machine.draw_from(seed);
        let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        let idle = Hold::open(machine.process(), WHICH, LEAST).expect("it joins");
        for n in 0..200_u8 {
            let len = if drawn.once_in(12) { 9_000 } else { 1 + drawn.below(400) as usize };
            writer.transact(|db| db.put(TREE, &[n], &vec![n; len])).expect("it is committed");
            if drawn.once_in(60) {
                writer.checkpoint().expect("a checkpoint");
            }
        }
        writer.sync().expect("it is synced");
        let mut wanted = rows_of(&mut writer);
        let me = writer.system().me();
        machine.write_back_fails(Name::Data);
        machine.kill(me);
        drop(writer);
        for (lock, of) in machine.held_by_the_dead() {
            machine.let_go(lock, of);
        }
        let mut later = Hold::open(machine.process(), WHICH, LEAST).expect("it joins");
        for round in 0..1 + drawn.below(4) as u8 {
            for n in 0..1 + drawn.below(3) as u8 {
                let key = [200 + round, n];
                later.transact(|db| db.put(TREE, &key, b"more")).expect("it is committed");
                wanted.insert(key.to_vec(), b"more".to_vec());
            }
            match later.checkpoint() {
                Ok(checkpoint) => taken += u64::from(checkpoint.is_some()),
                Err(Error::Poisoned) => {
                    later.recover().expect("it is recovered");
                }
                Err(failed) => panic!("seed {seed}: {failed:?}"),
            }
        }
        later.sync().expect("it is synced");
        drop((later, idle));
        machine.evict(Name::Data);
        machine.restart(seed);
        let mut after = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
        assert!(rows_of(&mut after) == wanted, "seed {seed}: what was answered durable is not there");
    }
    assert!(taken > 80, "{taken}");
}

/// Checkpoints whose record's sync is refused, one after another, each with the session recovered after it and with
/// commits after that: none was published, and the pages of none were held. The ones that were published are still
/// where a recovery may start, so the database opens after every process dies, or after the power is lost, to every
/// commit answered durable, however many records of the others the journal has.
// holds: recovery.finds-what-was-published
#[test]
fn a_checkpoint_that_was_never_published_hides_none_that_was() {
    let mut refused = 0;
    for tries in 1..5_u32 {
        for power in [false, true] {
            for seed in 0..6 {
                let at = format!("{tries} tries, power {power}, seed {seed}");
                let machine = Machine::new();
                machine.draw_from(seed);
                machine.sync_as(Syncing::AsLinux);
                let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
                let mut drawn = Drawn::new(seed);
                let mut wanted = Rows::new();
                let mut write = |hold: &mut Hold<Process>, wanted: &mut Rows, commits: u64| {
                    for _ in 0..commits {
                        let (k, byte) = (key(drawn.below(150)), b'a' + drawn.below(26) as u8);
                        hold.transact(|db| db.put(TREE, &k, &[byte; 200])).expect("it is committed");
                        wanted.insert(k, vec![byte; 200]);
                    }
                };
                for _ in 0..2 {
                    write(&mut hold, &mut wanted, 60);
                    hold.checkpoint().expect("a checkpoint");
                }
                for _ in 0..tries {
                    write(&mut hold, &mut wanted, 40);
                    // Durable already, so that the sync refused is that of the checkpoint's record.
                    hold.sync().expect("it is synced");
                    let segment = hold.journal().tail().segment;
                    machine.refuse_next_sync(Name::Segment(segment));
                    assert_eq!(hold.checkpoint(), Err(Error::Poisoned), "{at}");
                    hold.recover().unwrap_or_else(|failed| panic!("{at}: {failed:?}"));
                    refused += 1;
                    assert!(rows_of(&mut hold) == wanted, "{at}: after the recovery");
                }
                write(&mut hold, &mut wanted, 40);
                hold.sync().expect("it is synced");
                let me = hold.system().me();
                drop(hold);
                if power {
                    machine.restart(seed);
                } else {
                    machine.kill(me);
                    for (lock, of) in machine.held_by_the_dead() {
                        machine.let_go(lock, of);
                    }
                }
                let mut after = Hold::open(machine.process(), WHICH, LEAST)
                    .unwrap_or_else(|failed| panic!("{at}: it does not open: {failed:?}"));
                assert!(rows_of(&mut after) == wanted, "{at}: what was answered durable is not there");
            }
        }
    }
    assert_eq!(refused, 120);
}

/// The newest checkpoint does not verify, and a recovery falls back from it, which the contract covers one of. Then a
/// checkpoint's record is refused its sync and the session is recovered, commits going on. The one the database stood
/// on throughout is still where a recovery may start, though the journal has two records after it that are of none.
// holds: recovery.finds-what-was-published
#[test]
fn a_checkpoint_that_was_never_published_after_one_that_did_not_verify_hides_none() {
    for commits in [1, 20, 80] {
        for power in [false, true] {
            for seed in 0..8 {
                let at = format!("{commits} commits, power {power}, seed {seed}");
                let machine = Machine::new();
                machine.draw_from(seed);
                machine.sync_as(Syncing::AsLinux);
                let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
                let mut drawn = Drawn::new(seed);
                let mut wanted = Rows::new();
                let mut write = |hold: &mut Hold<Process>, wanted: &mut Rows, commits: u64| {
                    for _ in 0..commits {
                        let (k, byte) = (key(drawn.below(150)), b'a' + drawn.below(26) as u8);
                        hold.transact(|db| db.put(TREE, &k, &[byte; 200])).expect("it is committed");
                        wanted.insert(k, vec![byte; 200]);
                    }
                };
                for _ in 0..2 {
                    write(&mut hold, &mut wanted, 60);
                    hold.checkpoint().expect("a checkpoint");
                }
                let (root, _) = hold.lock_file().root().expect("a root");
                write(&mut hold, &mut wanted, commits);
                hold.sync().expect("it is synced");
                let closed = |machine: &Machine, mut hold: Hold<Process>| {
                    let me = hold.system().me();
                    drop(hold);
                    machine.kill(me);
                    for (lock, of) in machine.held_by_the_dead() {
                        machine.let_go(lock, of);
                    }
                };
                closed(&machine, hold);
                // What the newest checkpoint's sync left is not to be believed.
                let mut lies = machine.process();
                let mut data = lies.data().expect("there is data");
                data.write(root.get() * u64::from(PAGE) + 64, &[0x5A; 32]).expect("it is written");
                data.sync().expect("it is synced");
                let number = lies.me();
                drop(data);
                machine.kill(number);
                let mut hold = Hold::open(machine.process(), WHICH, LEAST).expect("it falls back");
                assert!(rows_of(&mut hold) == wanted, "{at}: it fell back");
                write(&mut hold, &mut wanted, commits);
                hold.sync().expect("it is synced");
                let segment = hold.journal().tail().segment;
                machine.refuse_next_sync(Name::Segment(segment));
                assert_eq!(hold.checkpoint(), Err(Error::Poisoned), "{at}");
                hold.recover().unwrap_or_else(|failed| panic!("{at}: {failed:?}"));
                write(&mut hold, &mut wanted, commits);
                hold.sync().expect("it is synced");
                if power {
                    drop(hold);
                    machine.restart(seed);
                } else {
                    closed(&machine, hold);
                }
                let mut after = Hold::open(machine.process(), WHICH, LEAST)
                    .unwrap_or_else(|failed| panic!("{at}: it does not open: {failed:?}"));
                assert!(rows_of(&mut after) == wanted, "{at}: what was answered durable is not there");
            }
        }
    }
}

/// The first checkpoint of a database is stopped at each of its calls in turn, where its process does not hold the
/// writer lock, and another process commits there, many times, each commit rewriting every row and so wanting pages.
/// A checkpoint once published is a tree that verifies whole, of the commit it says; and the next, stopped the same,
/// with one before it, is too.
// holds: reclaim.no-reuse-under-holder
#[test]
fn a_checkpoint_published_after_commits_were_made_as_it_was_taken_is_whole() {
    let (mut stopped, mut published) = (0, 0);
    for before in 0..3 {
        for call in 0.. {
            let at = format!("{before} before, call {call}");
            let machine = Machine::new();
            let by = Stalls::new();
            let watched = Watched { inner: machine.process(), by: Rc::clone(&by) as Rc<dyn Watcher> };
            let mut first = Hold::make(watched, PAGE, WHICH, LEAST, 1).expect("it is made");
            for round in 0..=before {
                for byte in b'a'..b'd' {
                    first.transact(|db| fill(db, &[byte + round; 70])).expect("it is committed");
                }
                if round < before {
                    first.checkpoint().expect("a checkpoint");
                }
            }
            let mut other = Hold::open(machine.process(), WHICH, LEAST).expect("it joins");
            other.catch_up().expect("it follows");
            let goes_on = move || {
                for byte in b'p'..b'v' {
                    other.transact(|db| fill(db, &[byte; 70])).expect("it is committed");
                }
                // Its process stays.
                drop(other);
            };
            *by.step.borrow_mut() = Some(Box::new(goes_on));
            by.made.set(0);
            by.at.set(call);
            let taken = first.checkpoint().unwrap_or_else(|failed| panic!("{at}: {failed:?}"));
            by.at.set(u64::MAX);
            stopped += u64::from(by.ran.get());
            let past = by.made.get() <= call;
            if let Some(of) = taken {
                published += 1;
                assert_eq!(first.lock_file().checkpoints().0, of, "{at}");
                let mut process = machine.process();
                let mut journal = Journal::open(&mut process, WHICH, LEAST).expect("it is found");
                let mut reading = journal.read();
                let mut found = None;
                while let Some((_, record)) = reading.next(&mut process).expect("it is read") {
                    if let Kind::Checkpoint { seq, root, space, .. } = record.kind
                        && seq == of
                    {
                        found = Some((root, space));
                    }
                }
                let (root, space) = found.expect("its record is there");
                let mut tree = tree::Db::open(process.data().expect("there is data")).expect("it opens");
                tree.follow(of, root, space).unwrap_or_else(|failed| panic!("{at}: {failed:?}"));
                tree.verify(Seq::NONE).unwrap_or_else(|failed| panic!("{at}: it is not whole: {failed:?}"));
            }
            // And the power is lost: what it stands on is there, or what the journal makes again is.
            let wanted = {
                first.sync().expect("it is synced");
                rows_of(&mut first)
            };
            drop(first);
            machine.restart(call);
            let mut after = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
            assert!(rows_of(&mut after) == wanted, "{at}: other rows after the power was lost");
            if past {
                break;
            }
        }
    }
    assert!(stopped > 30 && published > 100, "{stopped} stopped, {published} published");
}
