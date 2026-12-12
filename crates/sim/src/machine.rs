//! A simulated machine: the files of one database, the directory they are in, the lock file's memory, locks, a
//! clock, and the processes that use them, each through its own [`Process`].
//!
//! Every process's calls reach one state, so what one writes another reads, a lock one holds another is refused,
//! and a word one stores another loads. What a check does to the machine from outside is what the world does:
//! [`Machine::kill`] a process, [`Machine::let_go`] of a lock the dead held, [`Machine::advance`] the clock, and
//! [`Machine::restart`], after which every file is one of what a crash may leave of it, the directory one of what
//! a crash may leave of it, and the lock file's memory anything.
//!
//! **Who runs, and when, is not decided here.** Every call of a process first asks [`Turns::turn`], and a call
//! that must sleep asks [`Turns::sleep`]: a schedule over several processes answers those, running one at a time.
//! With none, every call runs at once, a call of a process that is dead panics, and a sleep that nothing could
//! end panics, since with one process running nothing else ever would.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};

use hardwood_kernel::system::{Fault, File, How, Lock, Shared, System};

use crate::{EIO, Sim, Syncing, crash};

/// What a file of the database is.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Name {
    /// The data file.
    Data,
    /// A journal segment, by its number.
    Segment(u64),
    /// A process's own lock file, by the process's number.
    Own(u64),
}

/// Where a lock is.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Held {
    /// The writer lock.
    Writer,
    /// The recovery lock.
    Recovery,
    /// The sync lock.
    Sync,
    /// The own lock of the process of this number.
    Own(u64),
}

/// What a schedule decides: who runs at each call, and how a sleep ends.
pub trait Turns: Send + Sync {
    /// The process is about to make a call. A schedule may run others first, or never come back: that is the
    /// process dying at this call, with nothing of it run after.
    fn turn(&self, machine: &Machine, process: u64);

    /// The process cannot go on until `ready` says it can. A schedule runs others until it does, or never comes
    /// back. It may also come back before, as a wait may for no reason: whoever sleeps looks again.
    fn sleep(&self, machine: &Machine, process: u64, ready: &dyn Fn(&Machine) -> bool);

    /// The process is about to write `sectors` sectors' worth. If it dies in that write, how many of them the
    /// system had taken when it did: the write is then torn where the process left it, and the process's next turn
    /// is its death. Nothing, for a write that is whole.
    fn dies_writing(&self, machine: &Machine, process: u64, sectors: usize) -> Option<usize> {
        let _ = (machine, process, sectors);
        None
    }
}

/// No schedule: one process at a time, run by whoever called it.
#[derive(Default)]
struct AtOnce {
    /// The process whose sleeps, one after another, have each ended only by its bound, with nothing but the clock
    /// moved since the first: its number, the clock as the first began, and the world as it was then.
    asleep: Mutex<Option<(u64, u64, u64)>>,
}

/// How long of the clock a process may sleep, wait after wait, each ended by its bound alone and nothing else moving,
/// before it is taken for a loop that sleeps for ever: an hour.
const SLEPT_FOR_EVER: u64 = 3_600_000;

impl Turns for AtOnce {
    fn turn(&self, machine: &Machine, process: u64) {
        // A dead process's code runs again only as its thread is unwound after a run, and then each call does
        // nothing: see `Process`.
        assert!(
            machine.is_alive(process) || machine.is_buried(process) || std::thread::panicking(),
            "process {process} is dead, and a call of it was run"
        );
    }

    fn sleep(&self, machine: &Machine, process: u64, ready: &dyn Fn(&Machine) -> bool) {
        if ready(machine) {
            return;
        }
        // With nothing else running, only the clock ends it, as it would a wait on a real system: at its bound. One
        // with no bound, or a lock waited for, is never ended.
        let Some(until) = machine.bound(process) else {
            panic!("process {process} sleeps, and with nothing else running nothing would wake it");
        };
        let (clock, world) = (machine.clock(), machine.world());
        let mut asleep = self.asleep.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match *asleep {
            Some((sleeper, since, was)) if sleeper == process && was == world => assert!(
                until - since <= SLEPT_FOR_EVER,
                "process {process} has slept from {since} ms to {until} ms of the clock, each sleep ended by its bound \
                 alone and nothing else moved: a wait that loops for ever"
            ),
            _ => *asleep = Some((process, clock, world)),
        }
        drop(asleep);
        machine.advance(until - clock);
        assert!(ready(machine), "process {process}'s sleep is not ended by its bound");
    }
}

/// One file's bytes, which every descriptor of it shares, and how many of its syncs have failed.
struct Stored {
    file: Sim,
    failures: u64,
}

impl Stored {
    fn new(syncing: Syncing) -> Stored {
        let mut file = Sim::new();
        file.keep_crashes();
        file.keep_no_log();
        file.sync_as(syncing);
        Stored { file, failures: 0 }
    }

    /// A file that holds `bytes`, all of them on the medium.
    fn holding(bytes: &[u8], syncing: Syncing) -> Stored {
        let mut stored = Stored::new(Syncing::Refused);
        stored.file.grow(bytes.len() as u64).expect("a file in memory grows");
        stored.file.write(0, bytes).expect("a file in memory is written");
        stored.file.sync().expect("a file in memory syncs");
        stored.file.sync_as(syncing);
        stored
    }
}

struct State {
    /// Every file there is or was and is still open, by where it is kept.
    stored: Vec<Option<Stored>>,
    /// The directory as it is: each name and the file it names.
    names: BTreeMap<Name, usize>,
    /// The directory as the last sync of it left it.
    durable: BTreeMap<Name, usize>,
    /// Each name changed since that sync, and each way it has been since, in order: a file, or none.
    changed: BTreeMap<Name, Vec<Option<usize>>>,
    shared: Option<Vec<u64>>,
    /// Each process's reader slots, by its number and the block. They are memory of its own lock file: found
    /// only while that file is named, kept for whoever was handed one after it is forgotten, and back with it if a
    /// restart brings the file back.
    blocks: BTreeMap<(u64, u32), Vec<u64>>,
    /// How many times each word has been woken.
    woken: BTreeMap<usize, u64>,
    /// For each process asleep in a wait on a word, the clock by which its wait ends at most.
    bounds: BTreeMap<u64, u64>,
    /// Who holds each lock, and how. A dead process holds what it held until the system lets it go.
    locks: BTreeMap<Held, Vec<(u64, How)>>,
    /// Each process there has been since the last restart, and whether it lives.
    processes: BTreeMap<u64, bool>,
    /// Those dead and buried: what is left of them may be dropped.
    buried: BTreeSet<u64>,
    /// The number the next process is given.
    next: u64,
    clock: u64,
    syncing: Syncing,
    /// What each file's draws begin from, mixed with where it is kept, once a check has said: `None` leaves each
    /// file's draws as a file's begin.
    seed: Option<u64>,
    restarts: u64,
    /// A call to refuse: to a file whose name it says, after how many more such calls.
    refusing: Option<(Which, u64)>,
}

/// Which files a call is counted over, by name.
type Which = fn(Name) -> bool;

/// The machine. Cloned, it is the same machine.
#[derive(Clone)]
pub struct Machine {
    state: Arc<Mutex<State>>,
    turns: Arc<dyn Turns>,
}

impl Default for Machine {
    fn default() -> Machine {
        Machine::new()
    }
}

impl Machine {
    /// A machine with an empty directory, no process, and no schedule.
    #[must_use]
    pub fn new() -> Machine {
        Machine::scheduled(Arc::new(AtOnce::default()))
    }

    /// A machine whose processes run as `turns` says.
    #[must_use]
    pub fn scheduled(turns: Arc<dyn Turns>) -> Machine {
        let state = State {
            stored: Vec::new(),
            names: BTreeMap::new(),
            durable: BTreeMap::new(),
            changed: BTreeMap::new(),
            shared: None,
            blocks: BTreeMap::new(),
            woken: BTreeMap::new(),
            bounds: BTreeMap::new(),
            locks: BTreeMap::new(),
            processes: BTreeMap::new(),
            buried: BTreeSet::new(),
            next: 1,
            clock: 0,
            syncing: Syncing::Refused,
            seed: None,
            restarts: 0,
            refusing: None,
        };
        Machine { state: Arc::new(Mutex::new(state)), turns }
    }

    /// The same machine, its processes from here run as `turns` says.
    #[must_use]
    pub fn with_turns(&self, turns: Arc<dyn Turns>) -> Machine {
        Machine { state: Arc::clone(&self.state), turns }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // A process that panicked while it held this is a check that failed; what it left is still worth reading.
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A process starts: it is given a number no process of this database has had. Its own lock file is made when
    /// it first takes its own lock, in the same step: a file there unlocked is a process gone, which another may
    /// forget, so one must never be there for a process that has not yet taken its lock.
    #[must_use]
    pub fn process(&self) -> Process {
        let mut state = self.state();
        let number = state.next;
        state.next += 1;
        state.processes.insert(number, true);
        Process { machine: self.clone(), number, syncs: true }
    }

    /// Draw from `seed` from here, for every file there is and every one made after: which sectors a sync that fails
    /// as Linux does writes and which it drops (`Syncing::AsLinux`), each file drawing apart from the others. A
    /// machine not told draws as one told nothing always has, and so the same for every run.
    pub fn draw_from(&self, seed: u64) {
        let mut state = self.state();
        state.seed = Some(seed);
        for (at, stored) in state.stored.iter_mut().enumerate() {
            if let Some(stored) = stored {
                stored.file.draw_from(mixed(seed, at as u64));
            }
        }
    }

    /// How a sync that fails fails, for every file from here.
    pub fn sync_as(&self, syncing: Syncing) {
        let mut state = self.state();
        state.syncing = syncing;
        for stored in state.stored.iter_mut().flatten() {
            stored.file.sync_as(syncing);
        }
    }

    /// The system lets go of what it held of the file of this name and had not written: a sector a failed sync
    /// marked clean without writing it is read from here, through every descriptor, as the medium has it. What was
    /// written and not given up on is as it was. Nothing, for a file that is not there.
    pub fn evict(&self, name: Name) {
        let mut state = self.state();
        if let Some(at) = state.names.get(&name).copied() {
            state.stored[at].as_mut().expect("named files are kept").file.evict();
        }
    }

    /// Refuse the next sync of the file of this name, as the system would refuse it.
    pub fn refuse_next_sync(&self, name: Name) {
        let mut state = self.state();
        let at = state.names[&name];
        state.stored[at].as_mut().expect("named files are kept").file.refuse_next(crate::Call::Sync);
    }

    /// The system writes back what is dirty of the file of this name, of its own accord, and fails, as Linux does:
    /// some of it is written and the rest marked clean and given up on. It is told to each descriptor open now, by
    /// that descriptor's next sync, and to none opened after.
    ///
    /// # Panics
    ///
    /// If there is no file of that name.
    pub fn write_back_fails(&self, name: Name) {
        let mut state = self.state();
        let (at, syncing) = (state.names[&name], state.syncing);
        let stored = state.stored[at].as_mut().expect("named files are kept");
        stored.file.sync_as(Syncing::AsLinux);
        stored.file.refuse_next(crate::Call::Sync);
        let written = stored.file.sync();
        assert!(written.is_err(), "a sync asked to be refused was not");
        stored.file.sync_as(syncing);
        stored.failures += 1;
    }

    /// Refuse one call to a file whose name `of` says, of whatever kind the call is (a read, a write, a grow or a
    /// sync): the one with `after` such calls before it, counted from now over every file `of` says, those made
    /// later included. `None` takes that back, if it has not come yet. The file refuses it as it refuses any ([`Sim::refuse_next`](crate::Sim::refuse_next)). It
    /// is how an operation is stopped at each of its calls in turn, when they reach files it makes as it goes.
    pub fn refuse_after(&self, of: Which, after: Option<u64>) {
        self.state().refusing = after.map(|after| (of, after));
    }

    /// Whether a call asked for by [`Machine::refuse_after`] is still to come.
    #[must_use]
    pub fn is_to_refuse(&self) -> bool {
        self.state().refusing.is_some()
    }

    /// Whether a process lives.
    #[must_use]
    pub fn is_alive(&self, process: u64) -> bool {
        self.state().processes.get(&process).copied().unwrap_or(false)
    }

    /// A process dies. What it held it holds until each lock is [let go](Machine::let_go).
    pub fn kill(&self, process: u64) {
        self.state().processes.insert(process, false);
    }

    /// What is left of a dead process may be dropped: what that runs of its code makes calls that do nothing, as they
    /// do of any dead process, and are not taken for a check's mistake.
    ///
    /// # Panics
    ///
    /// If it lives.
    pub fn bury(&self, process: u64) {
        assert!(!self.is_alive(process), "process {process} lives");
        self.state().buried.insert(process);
    }

    /// Whether a process is dead and buried.
    fn is_buried(&self, process: u64) -> bool {
        self.state().buried.contains(&process)
    }

    /// Each lock a dead process holds.
    #[must_use]
    pub fn held_by_the_dead(&self) -> Vec<(Held, u64)> {
        let state = self.state();
        let dead = |process: &u64| !state.processes.get(process).copied().unwrap_or(false);
        let mut held = Vec::new();
        for (lock, holders) in &state.locks {
            held.extend(holders.iter().filter(|(process, _)| dead(process)).map(|(process, _)| (*lock, *process)));
        }
        held
    }

    /// The system lets go of a lock a dead process held.
    ///
    /// # Panics
    ///
    /// If that process lives: a living process's locks are its own to let go.
    pub fn let_go(&self, lock: Held, process: u64) {
        let mut state = self.state();
        assert!(!state.processes.get(&process).copied().unwrap_or(false), "process {process} lives");
        if let Some(holders) = state.locks.get_mut(&lock) {
            holders.retain(|(holder, _)| *holder != process);
        }
    }

    /// Time passes.
    pub fn advance(&self, milliseconds: u64) {
        self.state().clock += milliseconds;
    }

    /// The clock, for a schedule.
    pub(crate) fn clock(&self) -> u64 {
        self.state().clock
    }

    /// The clock, and a word of the lock file's memory if it has been made, as they are now, taking no turn: for a
    /// check that watches what a process sees beside its calls without changing when anything runs.
    pub fn seen(&self, word: usize) -> (u64, Option<u64>) {
        let state = self.state();
        (state.clock, state.shared.as_ref().and_then(|words| words.get(word).copied()))
    }

    /// The bound of `process`'s wait on a word, if it is asleep in one that has a bound the clock can reach.
    fn bound(&self, process: u64) -> Option<u64> {
        self.state().bounds.get(&process).copied().filter(|until| *until < u64::MAX)
    }

    /// What a process asleep could find moved, as one number: the directory, the shared words and the reader slots,
    /// the wakes, the locks and who lives. Not the clock, nor the files' bytes, which a protocol says it moved in these.
    fn world(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let state = self.state();
        let mut hasher = std::hash::DefaultHasher::new();
        (&state.names, &state.changed, &state.shared, &state.blocks, &state.woken, &state.locks, &state.processes)
            .hash(&mut hasher);
        hasher.finish()
    }

    /// Of `processes`, those asleep in a wait on a word with a bound the clock can reach, the soonest bound.
    pub(crate) fn soonest_bound(&self, processes: &[u64]) -> Option<u64> {
        let state = self.state();
        processes
            .iter()
            .filter_map(|process| state.bounds.get(process))
            .copied()
            .filter(|until| *until < u64::MAX)
            .min()
    }

    /// The machine loses power and starts again, as `seed` says: every process is gone and every lock with it,
    /// each file is one of what a crash may leave of it, the directory one of what a crash may leave of it, and
    /// the lock file's memory is zeros or what it held, word by word.
    pub fn restart(&self, seed: u64) {
        let mut state = self.state();
        let mut drawn = seed;
        let mut below = |bound: u64| {
            drawn = drawn.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut mixed = drawn;
            mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            (mixed ^ (mixed >> 31)) % bound
        };
        // Each name is as the last sync of the directory left it or as any change since did.
        let mut names = BTreeMap::new();
        let every: Vec<Name> = state.durable.keys().chain(state.changed.keys()).copied().collect();
        for name in every {
            if names.contains_key(&name) {
                continue;
            }
            let mut ways = vec![state.durable.get(&name).copied()];
            ways.extend(state.changed.get(&name).into_iter().flatten().copied());
            let way = ways[below(ways.len() as u64) as usize];
            names.insert(name, way);
        }
        // Each file that is named is one of what a crash leaves of it; the rest are gone.
        let syncing = state.syncing;
        let mut stored = Vec::new();
        let mut kept = BTreeMap::new();
        for (name, way) in names {
            let Some(at) = way else { continue };
            let file = &state.stored[at].as_ref().expect("a file a name had is kept until a restart").file;
            let left = crash::drawn(file, below(u64::MAX));
            stored.push(Some(Stored::holding(&left, syncing)));
            kept.insert(name, stored.len() - 1);
        }
        state.stored = stored;
        state.durable.clone_from(&kept);
        state.names = kept;
        state.changed.clear();
        if let Some(words) = state.shared.as_mut() {
            for word in words.iter_mut() {
                if below(2) == 0 {
                    *word = 0;
                }
            }
        }
        // Reader slots are memory of the own lock files, which outlast a restart as the files do: each word zero
        // or what it held. A process whose file the restart did not keep has none.
        let named: Vec<u64> = state
            .names
            .keys()
            .filter_map(|name| match name {
                Name::Own(number) => Some(*number),
                Name::Data | Name::Segment(_) => None,
            })
            .collect();
        state.blocks.retain(|(owner, _), _| named.contains(owner));
        for words in state.blocks.values_mut() {
            for word in words.iter_mut() {
                if below(2) == 0 {
                    *word = 0;
                }
            }
        }
        state.woken.clear();
        state.locks.clear();
        for alive in state.processes.values_mut() {
            *alive = false;
        }
        state.restarts += 1;
    }

    /// The names the directory has.
    #[must_use]
    pub fn names(&self) -> Vec<Name> {
        self.state().names.keys().copied().collect()
    }

    /// The bytes of the file of this name as a process would read them, if there is one.
    #[must_use]
    pub fn bytes(&self, name: Name) -> Option<Vec<u8>> {
        let state = self.state();
        let at = *state.names.get(&name)?;
        Some(state.stored[at].as_ref()?.file.bytes().to_vec())
    }

    /// The lock file's memory, word by word, if it has been made.
    #[must_use]
    pub fn shared(&self) -> Option<Vec<u64>> {
        self.state().shared.clone()
    }

    /// The bytes of the file of this name that are surely on the medium, if there is one.
    #[must_use]
    pub fn synced(&self, name: Name) -> Option<Vec<u8>> {
        let state = self.state();
        let at = *state.names.get(&name)?;
        Some(state.stored[at].as_ref()?.file.synced().to_vec())
    }
}

impl State {
    /// A call of this kind is made to the file kept at `at`: if it is the one [`Machine::refuse_after`] asked
    /// for, the file is to refuse it.
    fn counted(&mut self, at: usize, call: crate::Call) {
        let Some((of, left)) = self.refusing else { return };
        let Some(name) = self.names.iter().find(|(_, kept)| **kept == at).map(|(name, _)| *name) else { return };
        if !of(name) {
            return;
        }
        if left == 0 {
            self.refusing = None;
            self.file(at).file.refuse_next(call);
        } else {
            self.refusing = Some((of, left - 1));
        }
    }

    fn keep(&mut self, mut stored: Stored) -> usize {
        let at = self.stored.len();
        if let Some(seed) = self.seed {
            stored.file.draw_from(mixed(seed, at as u64));
        }
        self.stored.push(Some(stored));
        at
    }

    /// Name a file, or take a name away.
    fn name(&mut self, name: Name, file: Option<usize>) {
        if self.names.get(&name).copied() == file {
            return;
        }
        match file {
            Some(at) => self.names.insert(name, at),
            None => self.names.remove(&name),
        };
        self.changed.entry(name).or_default().push(file);
    }

    fn file(&mut self, at: usize) -> &mut Stored {
        self.stored[at].as_mut().expect("an open file is kept")
    }

    fn holds(&self, lock: Held, process: u64) -> Option<How> {
        let holders = self.locks.get(&lock)?;
        holders.iter().find(|(holder, _)| *holder == process).map(|(_, how)| *how)
    }

    /// Whether `process` may be given a lock as `how` now.
    fn may(&self, lock: Held, how: How) -> bool {
        let holders = self.locks.get(&lock).map_or(&[][..], Vec::as_slice);
        match how {
            How::Exclusive => holders.is_empty(),
            How::Shared => holders.iter().all(|(_, held)| *held == How::Shared),
        }
    }
}

/// One process of the machine: what it asks of the system.
pub struct Process {
    machine: Machine,
    number: u64,
    /// Whether a sync of a file or of the directory puts anything on the medium.
    syncs: bool,
}

impl Process {
    /// The same process, as a system that does not sync: design.md's `test_no_sync`. A sync of a file or of the
    /// directory returns without writing, so what it writes lasts its death, the machine keeping it, and not a loss
    /// of power ([`Machine::restart`]).
    #[must_use]
    pub fn without_sync(self) -> Process {
        Process { syncs: false, ..self }
    }

    /// The machine it runs on.
    #[must_use]
    pub fn machine(&self) -> &Machine {
        &self.machine
    }

    /// Its number, which [`Machine::kill`] is given.
    #[must_use]
    pub fn number(&self) -> u64 {
        self.number
    }

    /// Its turn to make a call, and whether it lives to make it. A dead process's thread is unwound once a run is
    /// over, and what that runs of the kernel (a `Drop`) must change nothing: each call of a dead process does
    /// nothing and answers a fault.
    fn turn(&self) -> bool {
        self.machine.turns.turn(&self.machine, self.number);
        self.machine.is_alive(self.number)
    }

    fn held(&self, which: Lock) -> Held {
        match which {
            Lock::Writer => Held::Writer,
            Lock::Recovery => Held::Recovery,
            Lock::Sync => Held::Sync,
            Lock::Own => Held::Own(self.number),
            Lock::Of(other) => Held::Own(other),
        }
    }

    fn descriptor(&self, at: usize) -> Descriptor {
        let mut state = self.machine.state();
        let failures = state.file(at).failures;
        Descriptor { machine: self.machine.clone(), process: self.number, at, reported: failures, syncs: self.syncs }
    }
}

impl System for Process {
    type File = Descriptor;
    type Shared = Words;

    fn data(&mut self) -> Result<Descriptor, Fault> {
        if !self.turn() {
            return Err(Fault::Io(EIO));
        }
        let at = {
            let mut state = self.machine.state();
            match state.names.get(&Name::Data).copied() {
                Some(at) => at,
                None => {
                    let syncing = state.syncing;
                    let at = state.keep(Stored::new(syncing));
                    state.name(Name::Data, Some(at));
                    at
                }
            }
        };
        Ok(self.descriptor(at))
    }

    fn segments(&self) -> Result<Vec<u64>, Fault> {
        if !self.turn() {
            return Err(Fault::Io(EIO));
        }
        let state = self.machine.state();
        let numbers = state.names.keys().filter_map(|name| match name {
            Name::Segment(number) => Some(*number),
            Name::Data | Name::Own(_) => None,
        });
        Ok(numbers.collect())
    }

    fn segment(&mut self, number: u64, make: bool) -> Result<Option<Descriptor>, Fault> {
        if !self.turn() {
            return Err(Fault::Io(EIO));
        }
        let at = {
            let mut state = self.machine.state();
            match state.names.get(&Name::Segment(number)).copied() {
                Some(at) => Some(at),
                None if make => {
                    let syncing = state.syncing;
                    let at = state.keep(Stored::new(syncing));
                    state.name(Name::Segment(number), Some(at));
                    Some(at)
                }
                None => None,
            }
        };
        Ok(at.map(|at| self.descriptor(at)))
    }

    fn delete_segment(&mut self, number: u64) -> Result<(), Fault> {
        if !self.turn() {
            return Err(Fault::Io(EIO));
        }
        self.machine.state().name(Name::Segment(number), None);
        Ok(())
    }

    fn sync_directory(&mut self) -> Result<(), Fault> {
        if !self.turn() {
            return Err(Fault::Io(EIO));
        }
        if !self.syncs {
            return Ok(());
        }
        let mut state = self.machine.state();
        state.durable = state.names.clone();
        state.changed.clear();
        Ok(())
    }

    fn shared(&mut self, words: usize) -> Result<Words, Fault> {
        if !self.turn() {
            return Err(Fault::Io(EIO));
        }
        let mut state = self.machine.state();
        match &state.shared {
            Some(there) if there.len() != words => {
                return Err(Fault::Words { asked: words as u64, has: there.len() as u64 });
            }
            Some(_) => {}
            None => state.shared = Some(vec![0; words]),
        }
        Ok(Words { machine: self.machine.clone(), process: self.number, of: Memory::Lock })
    }

    fn slots(&mut self, of: u64, block: u32, words: usize) -> Result<Option<Words>, Fault> {
        if !self.turn() {
            return Err(Fault::Io(EIO));
        }
        let mut state = self.machine.state();
        if !state.names.contains_key(&Name::Own(of)) {
            return Ok(None);
        }
        match state.blocks.get(&(of, block)) {
            Some(there) if there.len() != words => {
                return Err(Fault::Words { asked: words as u64, has: there.len() as u64 });
            }
            Some(_) => {}
            None if of == self.number => {
                state.blocks.insert((of, block), vec![0; words]);
            }
            None => return Ok(None),
        }
        Ok(Some(Words { machine: self.machine.clone(), process: self.number, of: Memory::Slots(of, block) }))
    }

    fn me(&self) -> u64 {
        self.number
    }

    fn others(&self) -> Result<Vec<u64>, Fault> {
        if !self.turn() {
            return Err(Fault::Io(EIO));
        }
        let state = self.machine.state();
        let numbers = state.names.keys().filter_map(|name| match name {
            Name::Own(number) if *number != self.number => Some(*number),
            Name::Data | Name::Segment(_) | Name::Own(_) => None,
        });
        Ok(numbers.collect())
    }

    fn forget(&mut self, other: u64) -> Result<(), Fault> {
        if !self.turn() {
            return Err(Fault::Io(EIO));
        }
        let mut state = self.machine.state();
        assert!(
            state.holds(Held::Own(other), self.number).is_some(),
            "process {} forgets process {other}, whose lock it does not hold",
            self.number
        );
        state.name(Name::Own(other), None);
        Ok(())
    }

    fn lock(&mut self, which: Lock, how: How, wait: bool) -> Result<bool, Fault> {
        if !self.turn() {
            return Err(Fault::Io(EIO));
        }
        let lock = self.held(which);
        {
            let state = self.machine.state();
            assert!(state.holds(lock, self.number).is_none(), "process {} asks again for {which:?}", self.number);
        }
        // Taken under the one hold of the state that found it free, so that a schedule that runs another
        // process at the sleep cannot turn a wait into a try: a waiting call returns only once it is given.
        let ready = move |machine: &Machine| machine.state().may(lock, how);
        loop {
            {
                let mut state = self.machine.state();
                if state.may(lock, how) {
                    state.locks.entry(lock).or_default().push((self.number, how));
                    // Its own file is made as its own lock is taken, and is never there unlocked before.
                    if which == Lock::Own && !state.names.contains_key(&Name::Own(self.number)) {
                        let syncing = state.syncing;
                        let at = state.keep(Stored::new(syncing));
                        state.name(Name::Own(self.number), Some(at));
                    }
                    return Ok(true);
                }
                if !wait {
                    return Ok(false);
                }
            }
            self.machine.turns.sleep(&self.machine, self.number, &ready);
            if !self.machine.is_alive(self.number) {
                return Err(Fault::Io(EIO));
            }
        }
    }

    fn unlock(&mut self, which: Lock) -> Result<(), Fault> {
        if !self.turn() {
            return Err(Fault::Io(EIO));
        }
        let lock = self.held(which);
        if let Some(holders) = self.machine.state().locks.get_mut(&lock) {
            holders.retain(|(holder, _)| *holder != self.number);
        }
        Ok(())
    }

    fn wait(&self, word: usize, while_it_holds: u64, at_most: u64) -> Result<(), Fault> {
        if !self.turn() {
            return Err(Fault::Io(EIO));
        }
        let (woken, until) = {
            let state = self.machine.state();
            (state.woken.get(&word).copied().unwrap_or(0), state.clock.saturating_add(at_most))
        };
        // Ready once the word changes, a wake comes, or the clock passes what it was given.
        let ready = move |machine: &Machine| {
            let state = machine.state();
            let holds = state.shared.as_ref().map_or(0, |words| words[word]);
            holds != while_it_holds || state.woken.get(&word).copied().unwrap_or(0) != woken || state.clock >= until
        };
        if !ready(&self.machine) {
            self.machine.state().bounds.insert(self.number, until);
            self.machine.turns.sleep(&self.machine, self.number, &ready);
            self.machine.state().bounds.remove(&self.number);
        }
        Ok(())
    }

    fn wake(&self, word: usize) -> Result<(), Fault> {
        if !self.turn() {
            return Err(Fault::Io(EIO));
        }
        *self.machine.state().woken.entry(word).or_default() += 1;
        Ok(())
    }

    fn now(&self) -> u64 {
        let _ = self.turn();
        self.machine.state().clock
    }
}

/// A process's descriptor of a file every process shares.
pub struct Descriptor {
    machine: Machine,
    process: u64,
    at: usize,
    /// How many of the file's failed syncs this descriptor has been told of, or opened after.
    reported: u64,
    /// Whether a sync puts anything on the medium: as its process's.
    syncs: bool,
}

impl Descriptor {
    /// As [`Process`]'s: whether its process lives to make the call.
    fn turn(&self) -> bool {
        self.machine.turns.turn(&self.machine, self.process);
        self.machine.is_alive(self.process)
    }
}

impl File for Descriptor {
    fn len(&self) -> u64 {
        if !self.turn() {
            return 0;
        }
        self.machine.state().file(self.at).file.len()
    }

    fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
        if !self.turn() {
            return Err(Fault::Io(EIO));
        }
        let mut state = self.machine.state();
        state.counted(self.at, crate::Call::CopyOut);
        state.file(self.at).file.copy_out(at, into)
    }

    /// A process that dies in a write leaves it torn where it was: the sectors the system had taken are written,
    /// and the rest are not.
    fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
        if !self.turn() {
            return Err(Fault::Io(EIO));
        }
        self.machine.state().counted(self.at, crate::Call::Write);
        let sector = crate::SECTOR as u64;
        let sectors =
            if bytes.is_empty() { 0 } else { ((at + bytes.len() as u64 - 1) / sector - at / sector + 1) as usize };
        let taken =
            if sectors > 1 { self.machine.turns.dies_writing(&self.machine, self.process, sectors) } else { None };
        let Some(taken) = taken else {
            return self.machine.state().file(self.at).file.write(at, bytes);
        };
        // What lies in the first `taken` sectors the write reaches is written; the process then dies. With none
        // taken, a write that begins inside a sector would end before it begins: nothing of it is written.
        let end = ((at / sector + taken as u64) * sector).clamp(at, at + bytes.len() as u64);
        let kept = (end - at) as usize;
        {
            let mut state = self.machine.state();
            let file = &mut state.file(self.at).file;
            if Fault::past_the_end(at, bytes.len(), file.len()).is_none() && kept > 0 {
                let _ = file.write(at, &bytes[..kept]);
            }
        }
        self.machine.kill(self.process);
        let _ = self.turn();
        Err(Fault::Io(EIO))
    }

    fn grow(&mut self, len: u64) -> Result<(), Fault> {
        if !self.turn() {
            return Err(Fault::Io(EIO));
        }
        let mut state = self.machine.state();
        state.counted(self.at, crate::Call::Grow);
        state.file(self.at).file.grow(len)
    }

    /// As [`Descriptor::grow`], one call, with what was asked of the length handed on to be held to it.
    fn grow_from(&mut self, was: u64, len: u64) -> Result<(), Fault> {
        if !self.turn() {
            return Err(Fault::Io(EIO));
        }
        let mut state = self.machine.state();
        state.counted(self.at, crate::Call::Grow);
        state.file(self.at).file.grow_from(was, len)
    }

    /// A punch is one call to the system: a process that dies in it has punched all of it or none.
    fn punch(&mut self, at: u64, len: u64) -> Result<(), Fault> {
        if !self.turn() {
            return Err(Fault::Io(EIO));
        }
        let mut state = self.machine.state();
        state.counted(self.at, crate::Call::Punch);
        state.file(self.at).file.punch(at, len)
    }

    fn cut(&mut self, len: u64) -> Result<(), Fault> {
        if !self.turn() {
            return Err(Fault::Io(EIO));
        }
        let mut state = self.machine.state();
        state.counted(self.at, crate::Call::Cut);
        state.file(self.at).file.cut(len)
    }

    /// A sync that fails is told to the descriptor that asked and to every other open then, each once: a
    /// descriptor that syncs after a failure it has not been told of is told of it, whatever its own sync did.
    fn sync(&mut self) -> Result<(), Fault> {
        if !self.turn() {
            return Err(Fault::Io(EIO));
        }
        if !self.syncs {
            return Ok(());
        }
        let mut state = self.machine.state();
        state.counted(self.at, crate::Call::Sync);
        let stored = state.file(self.at);
        match stored.file.sync() {
            Err(fault) => {
                stored.failures += 1;
                self.reported = stored.failures;
                Err(fault)
            }
            Ok(()) if self.reported < stored.failures => {
                self.reported = stored.failures;
                Err(Fault::Io(EIO))
            }
            Ok(()) => Ok(()),
        }
    }

    fn syncs(&self) -> bool {
        self.syncs
    }
}

/// Which memory a [`Words`] reaches.
#[derive(Clone, Copy, Debug)]
enum Memory {
    /// The lock file's.
    Lock,
    /// A block of a process's reader slots.
    Slots(u64, u32),
}

/// A process's way to the lock file's memory, or to a block of reader slots.
pub struct Words {
    machine: Machine,
    process: u64,
    of: Memory,
}

impl Words {
    /// A call on a word, or what a dead process is answered.
    fn with<T>(&self, word: usize, dead: T, then: impl FnOnce(&mut u64) -> T) -> T {
        self.machine.turns.turn(&self.machine, self.process);
        if !self.machine.is_alive(self.process) {
            return dead;
        }
        let mut state = self.machine.state();
        let words = match self.of {
            Memory::Lock => state.shared.as_mut().expect("the memory was made when it was handed out"),
            Memory::Slots(of, block) => state.blocks.get_mut(&(of, block)).expect("a block handed out is kept"),
        };
        let held = words.len();
        then(words.get_mut(word).unwrap_or_else(|| panic!("word {word} of {held} is asked for")))
    }
}

impl Shared for Words {
    fn words(&self) -> usize {
        self.machine.turns.turn(&self.machine, self.process);
        if !self.machine.is_alive(self.process) {
            return 0;
        }
        let state = self.machine.state();
        match self.of {
            Memory::Lock => state.shared.as_ref().map_or(0, Vec::len),
            Memory::Slots(of, block) => state.blocks.get(&(of, block)).map_or(0, Vec::len),
        }
    }

    fn load(&self, word: usize) -> u64 {
        self.with(word, 0, |held| *held)
    }

    fn store(&self, word: usize, value: u64) {
        self.with(word, (), |held| *held = value);
    }

    /// A dead process sees every word as 0, as its loads do: a swap from 0 is answered as made and changes nothing,
    /// so that a loop of loads and swaps ends.
    fn swap(&self, word: usize, current: u64, new: u64) -> Result<u64, u64> {
        self.with(word, if current == 0 { Ok(0) } else { Err(0) }, |held| {
            if *held == current {
                *held = new;
                Ok(current)
            } else {
                Err(*held)
            }
        })
    }

    fn add(&self, word: usize, more: u64) -> u64 {
        self.with(word, 0, |held| {
            let was = *held;
            *held = was.wrapping_add(more);
            was
        })
    }
}

/// A seed and a file's place, mixed: splitmix64, as every draw here.
fn mixed(seed: u64, at: u64) -> u64 {
    let mut x = seed ^ at.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}
