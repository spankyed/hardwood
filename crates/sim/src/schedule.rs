//! Several processes on one machine, one running at a time, in an order drawn from a seed.
//!
//! Each process is a thread of the check's, and the kernel in it is the kernel as it ships: single-threaded, and
//! unaware that anything else runs. What makes it one process among several is the machine's [`Turns`]: at every
//! call of the seam the process gives up the turn, and the schedule chooses from a seed who goes next. So two
//! processes interleave at the grain of the seam's calls, which is the only grain at which they meet, and a run is
//! made again exactly from its seed, whatever the threads' own timing.
//!
//! **What the schedule does to them:**
//!
//! - **It kills.** A process dies at a call by its turn never coming back: no line of it runs after, no error is
//!   handed back, nothing is let go. Which call is said by [`Deaths`]. A process that dies in a write of several
//!   sectors may leave any number of them written.
//! - **It lets go of the dead's locks**, each at a turn it chooses, as a system does some time after a death.
//! - **It wakes sleepers.** A process that waits for a lock or a word sleeps until something has changed since it
//!   began to, and now and then is woken for nothing, as a wait may be.
//! - **It finds what never ends.** If every process that lives is asleep and nothing has changed, none will wake:
//!   the run ends there with that as its finding.
//! - **It fails the check when a process panics.** A check that fails inside a process (an assert of the kernel's
//!   or of the part's) is the end of the run: every other process is unwound at its next call, as at any run's
//!   end, and the run panics on the check's own thread, naming the process, what it said and the seed. A check
//!   that runs the schedule cannot miss it by not reading what came of the run; and a process waiting for what
//!   only the failed one would have done does not wait on, which it would until a runner's limit, since nothing
//!   else it waits for changes.
//! - **It ends a run that goes on.** A run that passes [`TURNS`] turns fails, naming each process that lives,
//!   whether it wants a turn or sleeps, and how many calls it has made: a process that waits for what never comes,
//!   by looking again and again where nothing panicked, ends in seconds and not at a runner's limit.
//! - **It moves the clock**, by a lease's length at a turn now and then, so that a stall is one step.
//!
//! **What it does not do yet:**
//!
//! - **Kill a process while it sleeps in a lock wait.** One that is woken takes the lock inside the same call,
//!   and its death comes at its next turn, holding the lock, which then lingers until the system lets it go. A
//!   real process killed while blocked never holds the lock. The run here is the harsher of the two, and misses
//!   only who is given the lock next when the dead waiter was first in line, which the design assumes nothing of.
//! - **Choose against one process.** A sleeper is woken by any change, and the choice among those ready is drawn
//!   from the seed, which is fair in practice and not in proof. A check of `open.every-opener-opens` that wants
//!   the adversary, a waiter always passed over, needs a schedule that chooses against it; [`Turns`] allows one.
//!
//! When a run is over the dead are unwound, with a payload of their own, and what that runs of them changes
//! nothing: a dead process's calls do nothing (`machine`).

use std::collections::BTreeMap;
use std::panic::{self, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;

use hardwood_kernel::system::System;

use crate::machine::{Machine, Process, Turns};

/// The payload a dead process's thread is unwound with once a run is over.
pub struct Died;

/// When processes die.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Deaths {
    /// None.
    None,
    /// The process started `nth` (from zero) dies at its call numbered `call` (from zero), if it makes that many.
    At {
        /// Which process, in the order the run was given them.
        nth: usize,
        /// Which of its calls.
        call: u64,
    },
    /// Each call of every process is its death one time in this many, by the seed, until `most` have died.
    OneIn {
        /// How seldom.
        one_in: u64,
        /// How many may.
        most: usize,
    },
}

/// What came of a run.
#[derive(Debug, Default)]
pub struct Outcome {
    /// Each process, by its number, and what became of it.
    pub ended: BTreeMap<u64, Ended>,
    /// What the run found, if anything: every process asleep with nothing to wake one. A process that panicked is
    /// not a finding: [`run`] panics with it.
    pub finding: Option<String>,
    /// How many turns were taken in all.
    pub turns: u64,
    /// The turns, in order: whose each was.
    pub trace: Vec<u64>,
    /// How many times, after a death, every process that lived slept with nothing to wake one but the clock, and
    /// the clock was brought to the soonest of their bounds.
    pub bounds: u64,
}

/// What became of one process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// It ran to its end.
    Finished,
    /// It died at its call of this number.
    Died(u64),
    /// It was asleep when the run ended with nothing to wake it.
    Asleep,
    /// It panicked: a check inside it failed. No [`Outcome`] says it, since [`run`] then panics; it is how the run
    /// holds a process that panicked until every other has ended.
    Panicked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Is {
    /// Waiting for its first turn.
    Starting,
    /// Wants a turn.
    Ready,
    /// Asleep since the change of this number: it is woken only by a later one, or for nothing.
    Asleep(u64),
    Over(Ended),
}

struct Inner {
    /// Whether the clock jumps thirty seconds now and then, whatever runs, so that leases expire: [`run_still`].
    jumps: bool,
    drawn: u64,
    deaths: Deaths,
    died: usize,
    /// The process whose turn it is, if any.
    running: Option<u64>,
    is: BTreeMap<u64, Is>,
    /// The processes in the order they were given, for `Deaths::At`.
    order: Vec<u64>,
    calls: BTreeMap<u64, u64>,
    /// Bumped by every turn: something may have changed.
    changes: u64,
    over: bool,
    outcome: Outcome,
    /// The first process that panicked, and what it said: the run panics with it once it is over.
    panicked: Option<String>,
}

impl Inner {
    fn below(&mut self, bound: u64) -> u64 {
        self.drawn = self.drawn.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = self.drawn;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        (mixed ^ (mixed >> 31)) % bound.max(1)
    }

    /// Whether `process` dies at the call it is about to make.
    fn dies(&mut self, process: u64) -> bool {
        let call = self.calls.get(&process).copied().unwrap_or(0);
        match self.deaths.clone() {
            Deaths::None => false,
            Deaths::At { nth, call: at } => self.order.get(nth) == Some(&process) && call == at,
            Deaths::OneIn { one_in, most } => self.died < most && self.below(one_in) == 0,
        }
    }

    /// Choose who goes next, and do what the world does between turns. `None` when nothing can go.
    fn choose(&mut self, machine: &Machine) -> Option<u64> {
        // The system lets go of a lock of the dead now and then, and the clock moves.
        let held = machine.held_by_the_dead();
        if !held.is_empty() && self.below(3) == 0 {
            let (lock, process) = held[self.below(held.len() as u64) as usize];
            machine.let_go(lock, process);
            self.changes += 1;
        }
        // Drawn whether or not the clock jumps, so a seed runs in the same order in a run that holds it still.
        if self.below(16) == 0 && self.jumps {
            machine.advance(30_000);
            self.changes += 1;
        }
        let changes = self.changes;
        let mut can: Vec<u64> = Vec::new();
        let mut woken_for_nothing: Vec<u64> = Vec::new();
        for (process, is) in &self.is {
            match is {
                Is::Starting | Is::Ready => can.push(*process),
                Is::Asleep(since) if *since < changes => can.push(*process),
                Is::Asleep(_) => woken_for_nothing.push(*process),
                Is::Over(_) => {}
            }
        }
        if can.is_empty() && !woken_for_nothing.is_empty() {
            // Every process that lives is asleep and nothing has changed since each slept. A lock of the dead may
            // yet be let go, and that would change something.
            if let Some(&(lock, process)) = machine.held_by_the_dead().first() {
                machine.let_go(lock, process);
                self.changes += 1;
                return self.choose(machine);
            }
            // A process died in this run, and the system may have let go of what it held after one that tried it was
            // refused and before that one slept: nobody wakes a word for the dead, and a wait on one is bounded for
            // that. The clock comes to the soonest bound, which ends that sleep. With no death, a sleep that only its
            // bound would end is a wake lost, and is found.
            if self.died > 0
                && let Some(until) = machine.soonest_bound(&woken_for_nothing)
            {
                machine.advance(until.saturating_sub(machine.clock()));
                self.changes += 1;
                self.outcome.bounds += 1;
                return self.choose(machine);
            }
            for process in woken_for_nothing {
                self.is.insert(process, Is::Over(Ended::Asleep));
            }
            let asleep: Vec<String> =
                self.is.iter().filter(|(_, is)| **is == Is::Over(Ended::Asleep)).map(|(p, _)| p.to_string()).collect();
            self.outcome.finding.get_or_insert_with(|| {
                format!("processes {} sleep, and nothing that runs could wake them", asleep.join(", "))
            });
            return None;
        }
        // Now and then one asleep is woken though nothing changed, as a wait may return for no reason.
        if !woken_for_nothing.is_empty() && self.below(20) == 0 {
            can.push(woken_for_nothing[self.below(woken_for_nothing.len() as u64) as usize]);
        }
        if can.is_empty() {
            return None;
        }
        Some(can[self.below(can.len() as u64) as usize])
    }
}

/// A schedule: what decides, for a machine, who runs at each turn.
pub struct Schedule {
    inner: Mutex<Inner>,
    turned: Condvar,
}

impl Schedule {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Hand the turn on from `process`, and wait until it comes back to it, or the run is over.
    fn hand_on<'a>(
        &'a self,
        machine: &Machine,
        mut inner: MutexGuard<'a, Inner>,
        process: u64,
    ) -> MutexGuard<'a, Inner> {
        let next = inner.choose(machine);
        inner.running = next;
        if next.is_none() {
            inner.over = true;
        }
        self.turned.notify_all();
        while inner.running != Some(process) && !inner.over {
            inner = self.turned.wait(inner).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        inner
    }

    /// End a thread that the run is over for: it is unwound, and what that runs of it does nothing.
    fn unwind(machine: &Machine, process: u64) -> ! {
        machine.kill(process);
        panic::resume_unwind(Box::new(Died))
    }

    /// The process dies at this turn: marked so, and its turn never comes back.
    fn die<'a>(&'a self, machine: &Machine, mut inner: MutexGuard<'a, Inner>, process: u64) -> ! {
        let call = inner.calls.get(&process).copied().unwrap_or(0);
        inner.died += 1;
        inner.is.insert(process, Is::Over(Ended::Died(call)));
        machine.kill(process);
        inner.changes += 1;
        self.park_dead(machine, inner, process)
    }

    /// A dead process: it hands the turn on if it has it, and its thread waits for the run to be over and is
    /// then unwound.
    fn park_dead<'a>(&'a self, machine: &Machine, mut inner: MutexGuard<'a, Inner>, process: u64) -> ! {
        if inner.running == Some(process) {
            let next = inner.choose(machine);
            inner.running = next;
            if next.is_none() {
                inner.over = true;
            }
            self.turned.notify_all();
        }
        while !inner.over {
            inner = self.turned.wait(inner).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        drop(inner);
        Schedule::unwind(machine, process)
    }

    /// A process found dead at its turn, killed by a death in a write or from outside the run.
    fn found_dead<'a>(&'a self, machine: &Machine, mut inner: MutexGuard<'a, Inner>, process: u64) -> ! {
        if !matches!(inner.is.get(&process), Some(Is::Over(_))) {
            let call = inner.calls.get(&process).copied().unwrap_or(0);
            inner.is.insert(process, Is::Over(Ended::Died(call)));
        }
        inner.changes += 1;
        self.park_dead(machine, inner, process)
    }
}

impl Turns for Schedule {
    fn turn(&self, machine: &Machine, process: u64) {
        if thread::panicking() {
            // A dead process's code runs only as it is unwound, and its calls do nothing.
            return;
        }
        let mut inner = self.lock();
        if !machine.is_alive(process) {
            self.found_dead(machine, inner, process);
        }
        if inner.over {
            drop(inner);
            Schedule::unwind(machine, process);
        }
        if inner.dies(process) {
            self.die(machine, inner, process);
        }
        *inner.calls.entry(process).or_default() += 1;
        inner.changes += 1;
        inner.outcome.turns += 1;
        inner.outcome.trace.push(process);
        if inner.outcome.turns > TURNS {
            let living: Vec<String> = inner
                .is
                .iter()
                .filter(|(_, is)| !matches!(is, Is::Over(_)))
                .map(|(number, is)| {
                    let calls = inner.calls.get(number).copied().unwrap_or(0);
                    format!("process {number} {is:?} at call {calls}")
                })
                .collect();
            let said = format!("the run passed {TURNS} turns: {}", living.join(", "));
            inner.panicked.get_or_insert(said);
            inner.over = true;
            self.turned.notify_all();
            drop(inner);
            Schedule::unwind(machine, process);
        }
        inner.is.insert(process, Is::Ready);
        let inner = self.hand_on(machine, inner, process);
        if inner.over {
            drop(inner);
            Schedule::unwind(machine, process);
        }
    }

    fn sleep(&self, machine: &Machine, process: u64, _ready: &dyn Fn(&Machine) -> bool) {
        if thread::panicking() {
            return;
        }
        let mut inner = self.lock();
        if !machine.is_alive(process) {
            self.found_dead(machine, inner, process);
        }
        let since = inner.changes;
        inner.is.insert(process, Is::Asleep(since));
        let inner = self.hand_on(machine, inner, process);
        if inner.over {
            drop(inner);
            Schedule::unwind(machine, process);
        }
    }

    fn dies_writing(&self, machine: &Machine, process: u64, sectors: usize) -> Option<usize> {
        if thread::panicking() || !machine.is_alive(process) {
            return None;
        }
        let mut inner = self.lock();
        // A death at a numbered call is a death at its turn, before the call: only a death drawn from the seed
        // falls inside a write.
        if !matches!(inner.deaths, Deaths::OneIn { .. }) || !inner.dies(process) {
            return None;
        }
        // It dies in this write: the system had taken some of its sectors, from none to all but one. Its next turn
        // is its death.
        let taken = inner.below(sectors as u64) as usize;
        let call = inner.calls.get(&process).copied().unwrap_or(0);
        inner.died += 1;
        inner.is.insert(process, Is::Over(Ended::Died(call)));
        Some(taken)
    }
}

/// The most turns a run may take. The longest run of the checks took 41,155 (2026-12-09, measured across the
/// workspace): this is about five times that, so a run that climbs toward it is seen long before a run that
/// goes on for ever is mistaken for one that is slow.
pub const TURNS: u64 = 200_000;

/// A process's part in a run: what it does with the system it is given.
pub type Part = Box<dyn FnOnce(&mut Process) + Send>;

/// Run `parts` on `machine`, each as a process of its own, one at a time in an order drawn from `seed`, dying as
/// `deaths` says. Returns once every process has ended, died, or slept with nothing to wake it.
///
/// # Panics
///
/// If a thread cannot be started, and once the run is over if a process panicked: with the first that did, what it
/// said, and the seed.
pub fn run(machine: &Machine, seed: u64, deaths: Deaths, parts: Vec<Part>) -> Outcome {
    started(machine, seed, deaths, parts, true)
}

/// [`run`], with no jump of thirty seconds: the clock moves only where every process that lives sleeps after a death,
/// to the soonest bound, as in [`run`]. So nothing is ever slow by the clock while it takes its turns, which a check
/// of what is done only once a holder has made no progress for a while holds against.
pub fn run_still(machine: &Machine, seed: u64, deaths: Deaths, parts: Vec<Part>) -> Outcome {
    started(machine, seed, deaths, parts, false)
}

fn started(machine: &Machine, seed: u64, deaths: Deaths, parts: Vec<Part>, jumps: bool) -> Outcome {
    let schedule = Arc::new(Schedule {
        inner: Mutex::new(Inner {
            jumps,
            drawn: seed,
            deaths,
            died: 0,
            running: None,
            is: BTreeMap::new(),
            order: Vec::new(),
            calls: BTreeMap::new(),
            changes: 0,
            over: false,
            outcome: Outcome::default(),
            panicked: None,
        }),
        turned: Condvar::new(),
    });
    let on = machine.with_turns(schedule.clone());
    let mut threads = Vec::new();
    {
        let mut inner = schedule.lock();
        for part in parts {
            let mut process = on.process();
            let number = process.me();
            inner.is.insert(number, Is::Starting);
            inner.order.push(number);
            let schedule = schedule.clone();
            let on = on.clone();
            let thread = thread::Builder::new()
                .name(format!("process {number}"))
                .spawn(move || {
                    // Its first turn, before any of its calls.
                    {
                        let mut inner = schedule.lock();
                        while inner.running != Some(number) && !inner.over {
                            inner = schedule.turned.wait(inner).unwrap_or_else(std::sync::PoisonError::into_inner);
                        }
                        if inner.over {
                            return;
                        }
                    }
                    let ran = panic::catch_unwind(AssertUnwindSafe(|| part(&mut process)));
                    let mut inner = schedule.lock();
                    match ran {
                        Ok(()) => {
                            inner.is.insert(number, Is::Over(Ended::Finished));
                        }
                        Err(payload) if payload.is::<Died>() => {}
                        Err(payload) => {
                            let said = payload
                                .downcast_ref::<String>()
                                .cloned()
                                .or_else(|| payload.downcast_ref::<&str>().map(|said| (*said).to_string()))
                                .unwrap_or_default();
                            inner.panicked.get_or_insert(format!("process {number} panicked: {said}"));
                            inner.is.insert(number, Is::Over(Ended::Panicked));
                            on.kill(number);
                            inner.over = true;
                        }
                    }
                    if inner.running == Some(number) {
                        inner.changes += 1;
                        let next = inner.choose(&on);
                        inner.running = next;
                        if next.is_none() {
                            inner.over = true;
                        }
                        schedule.turned.notify_all();
                    }
                })
                .expect("a thread starts");
            threads.push((number, thread));
        }
        let first = inner.choose(&on);
        inner.running = first;
        inner.over = first.is_none();
        schedule.turned.notify_all();
    }
    for (_, thread) in threads {
        let _ = thread.join();
    }
    let mut inner = schedule.lock();
    if let Some(panicked) = inner.panicked.take() {
        drop(inner);
        panic!("seed {seed:#x}: {panicked}");
    }
    let mut outcome = std::mem::take(&mut inner.outcome);
    for (process, is) in &inner.is {
        let ended = match is {
            Is::Over(ended) => *ended,
            Is::Starting | Is::Ready | Is::Asleep(_) => Ended::Asleep,
        };
        outcome.ended.insert(*process, ended);
    }
    outcome
}
