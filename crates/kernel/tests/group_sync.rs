//! One sync at a time across processes (D3b, `durable.one-sync-at-a-time-past-a-stopped-holder`, `docs/design.md`,
//! Group sync). Every sync of the journal or the data file is made by the process that holds the sync lock; the lock is
//! only tried, never waited for in a call, nor is the writer lock by a process waiting for durability; nobody holding
//! it waits for the writer lock; whoever lets it go wakes the word after, before its next call; a recovery and the
//! epoch it begins sync under it; one that takes it after another's sync covered its commit syncs nothing; a waiter
//! spins not, refused no more often than it sleeps; and processes that wait at once for commits made before them are
//! answered by one sync between them. Each process of the simulated machine runs in an order a seed draws, and its
//! every call for a lock and every sync is logged by a wrapper of its system.

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Error, Hold};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::{Fault, File, How, Lock, System};
use hardwood_sim::Syncing;
use hardwood_sim::machine::{Machine, Name, Process};
use hardwood_sim::schedule::{self, Deaths, Part};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;

/// What the processes asked, between them.
#[derive(Default, Debug)]
struct Log {
    /// Who holds the sync lock, as the system gave it.
    holder: Option<u64>,
    /// Each sync of a segment or of the data file: by whom, of which file, and whether it held the sync lock.
    syncs: Vec<(u64, String, bool)>,
    /// For each of those, how many sleeps its process in the round being counted had slept before it.
    slept_before: Vec<usize>,
    /// Processes that have begun the round being counted.
    waiting: BTreeSet<u64>,
    /// Calls for the sync lock that would have waited in the call.
    blocked: usize,
    /// Calls for the writer lock, waiting, by a process holding the sync lock.
    writer_under_sync: usize,
    /// Calls for the writer lock, waiting, by a process in the round being counted.
    writer_waited: usize,
    /// By each process in the round being counted: its tries of the sync lock or the writer lock, and its sleeps.
    tries: BTreeMap<u64, Tries>,
    /// Wakes of the word made by processes in the round being counted.
    wakes: usize,
    /// Processes that let the sync lock or the writer lock go and have not woken the word since.
    owed: BTreeSet<u64>,
    /// Calls made by a process that owed a wake: a let go of a lock not followed by one.
    unwoken: usize,
    /// How many times each process in the round being counted gave up on the sync lock.
    passed: BTreeMap<u64, u64>,
    /// Of each process in the round being counted, its looks to vouch as it counts them (`Hold::vouch_looks`): those
    /// that found a record wanted, their tries of the writer lock taken and refused, and their waits.
    looked: BTreeMap<u64, (u64, u64, u64, u64)>,
    /// Rounds of the round being counted that took the writer lock, to append again or to wait for a commit being
    /// published as they looked.
    writer_rounds: usize,
    /// Grants of the writer lock to another process while the holder of the sync lock has synced the data file in
    /// this hold of it, so far; and all of those once the holds have ended.
    granted_in_hold: usize,
    synced_the_data: bool,
    granted_in_checkpoints: usize,
}

impl Log {
    /// Every let go of the sync lock or the writer lock was followed by a wake, before its process made any other call
    /// for a lock or a sleep, and before it ended.
    fn woke_after_every_let_go(&self) -> bool {
        self.unwoken == 0 && self.owed.is_empty()
    }

    fn owes(&mut self, me: u64) {
        if self.owed.contains(&me) {
            self.unwoken += 1;
        }
    }
}

type Shared = Arc<Mutex<Log>>;

/// A waiter's tries of a lock, taken and refused, and its sleeps.
#[derive(Default, Clone, Copy, Debug)]
struct Tries {
    taken: usize,
    refused: usize,
    sleeps: usize,
}

/// What a test runs once, from inside a process's call.
type Once<'p> = Box<dyn FnOnce() + 'p>;

/// A process whose calls for locks and syncs are logged: and, once, something run as it calls for the sync lock, at
/// the call of that number counted from 0, before the call is made; and, once, something run as it syncs a segment,
/// after it has noted what the sync covers and before the sync is made.
struct Watched<'p> {
    process: &'p mut Process,
    log: Shared,
    hook: RefCell<Option<(usize, Once<'p>)>>,
    during: Rc<RefCell<Option<Once<'p>>>>,
}

/// A file of that process: the data file, or a segment by its number.
struct Of<'p> {
    file: <Process as System>::File,
    name: String,
    me: u64,
    log: Shared,
    during: Rc<RefCell<Option<Once<'p>>>>,
}

impl File for Of<'_> {
    fn len(&self) -> u64 {
        self.file.len()
    }

    fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
        self.file.copy_out(at, into)
    }

    fn compare(&self, at: u64, len: usize, with: &[u8]) -> Result<Ordering, Fault> {
        self.file.compare(at, len, with)
    }

    fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
        self.file.write(at, bytes)
    }

    fn grow(&mut self, len: u64) -> Result<(), Fault> {
        self.file.grow(len)
    }

    fn punch(&mut self, at: u64, len: u64) -> Result<(), Fault> {
        self.file.punch(at, len)
    }

    fn cut(&mut self, len: u64) -> Result<(), Fault> {
        self.file.cut(len)
    }

    fn sync(&mut self) -> Result<(), Fault> {
        {
            let mut log = self.log.lock().expect("held");
            let held = log.holder == Some(self.me);
            if held && self.name == "data" {
                log.synced_the_data = true;
            }
            log.syncs.push((self.me, self.name.clone(), held));
            let slept = log.tries.get(&self.me).map_or(0, |tries| tries.sleeps);
            log.slept_before.push(slept);
        }
        if self.name.starts_with("segment") {
            let during = self.during.borrow_mut().take();
            if let Some(run) = during {
                run();
            }
        }
        self.file.sync()
    }

    fn syncs(&self) -> bool {
        self.file.syncs()
    }
}

impl<'p> Watched<'p> {
    fn new(process: &'p mut Process, log: &Shared) -> Watched<'p> {
        Watched { process, log: Arc::clone(log), hook: RefCell::new(None), during: Rc::default() }
    }

    fn of(&self, file: <Process as System>::File, name: String) -> Of<'p> {
        Of { file, name, me: self.process.me(), log: Arc::clone(&self.log), during: Rc::clone(&self.during) }
    }
}

impl<'p> System for Watched<'p> {
    type File = Of<'p>;
    type Shared = <Process as System>::Shared;

    fn data(&mut self) -> Result<Of<'p>, Fault> {
        let file = self.process.data()?;
        Ok(self.of(file, "data".into()))
    }

    fn segments(&self) -> Result<Vec<u64>, Fault> {
        self.process.segments()
    }

    fn segment(&mut self, number: u64, make: bool) -> Result<Option<Of<'p>>, Fault> {
        let file = self.process.segment(number, make)?;
        Ok(file.map(|file| self.of(file, format!("segment {number}"))))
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
        let me = self.process.me();
        {
            let mut log = self.log.lock().expect("held");
            log.owes(me);
            if which == Lock::Sync && wait {
                log.blocked += 1;
            }
            if which == Lock::Writer && wait && log.holder == Some(me) {
                log.writer_under_sync += 1;
            }
            if which == Lock::Writer && wait && log.waiting.contains(&me) {
                log.writer_waited += 1;
            }
        }
        if which == Lock::Sync {
            let mut hook = self.hook.borrow_mut();
            let now = match hook.as_mut() {
                Some((0, _)) => hook.take().map(|(_, run)| run),
                Some((n, _)) => {
                    *n -= 1;
                    None
                }
                None => None,
            };
            drop(hook);
            if let Some(run) = now {
                run();
            }
        }
        let taken = self.process.lock(which, how, wait)?;
        if which == Lock::Writer && taken {
            let mut log = self.log.lock().expect("held");
            if log.waiting.contains(&me) {
                log.writer_rounds += 1;
            }
            if log.holder.is_some_and(|holder| holder != me) && log.synced_the_data {
                log.granted_in_hold += 1;
            }
        }
        if matches!(which, Lock::Sync | Lock::Writer) && !wait {
            let mut log = self.log.lock().expect("held");
            if log.waiting.contains(&me) {
                let tries = log.tries.entry(me).or_default();
                if taken {
                    tries.taken += 1;
                } else {
                    tries.refused += 1;
                }
            }
        }
        if which == Lock::Sync && taken {
            let mut log = self.log.lock().expect("held");
            assert_eq!(log.holder, None, "the system gave the sync lock to {me} while {:?} held it", log.holder);
            log.holder = Some(me);
        }
        Ok(taken)
    }

    fn unlock(&mut self, which: Lock) -> Result<(), Fault> {
        let me = self.process.me();
        if which == Lock::Sync {
            // One that gave up on the lock does without it, and lets go of nothing: the system would let go of nothing
            // either, so only this sees it.
            let holder = self.log.lock().expect("held").holder;
            assert_eq!(holder, Some(me), "process {me} let go of the sync lock, held by {holder:?}");
        }
        self.process.unlock(which)?;
        let mut log = self.log.lock().expect("held");
        if which == Lock::Sync {
            log.holder = None;
            log.granted_in_checkpoints += core::mem::take(&mut log.granted_in_hold);
            log.synced_the_data = false;
        }
        if matches!(which, Lock::Sync | Lock::Writer) {
            log.owed.insert(self.process.me());
        }
        Ok(())
    }

    fn wait(&self, word: usize, while_it_holds: u64, at_most: u64) -> Result<(), Fault> {
        let me = self.process.me();
        let mut log = self.log.lock().expect("held");
        log.owes(me);
        if log.waiting.contains(&me) {
            log.tries.entry(me).or_default().sleeps += 1;
        }
        drop(log);
        self.process.wait(word, while_it_holds, at_most)
    }

    fn wake(&self, word: usize) -> Result<(), Fault> {
        let me = self.process.me();
        let mut log = self.log.lock().expect("held");
        if log.waiting.contains(&me) {
            log.wakes += 1;
        }
        log.owed.remove(&me);
        drop(log);
        self.process.wake(word)
    }

    fn now(&self) -> u64 {
        self.process.now()
    }
}

/// A database made, its making synced, and `commits` commits made by a process that keeps it open and syncs none of
/// them: what it answers is that process, the newest commit, and the machine.
fn made(commits: u8) -> (Machine, Hold<Process>, Seq) {
    let machine = Machine::new();
    let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    maker.sync().expect("what making wrote is synced");
    let mut newest = Seq::NONE;
    for n in 0..commits {
        (newest, ()) = maker.transact(|db| db.put(b"t", &[n], &[n; 64]).map(|_| ())).expect("it is committed");
    }
    (machine, maker, newest)
}

/// Four processes that open and wait at once for the commits another made, in every order a seed draws, are
/// answered by one sync of the journal between them, made under the sync lock: the one that takes it first syncs
/// everything committed, and the others find the durable number come to the newest commit. Written before it was
/// read: one sync, of segment 0, on each of 32 seeds; before D3b each that found the number short synced again.
///
/// A waiter's loop has no counted bound in the kernel: it ends when it takes a lock or finds its commit durable, by
/// the model's leads-to. So that one that spins shows as a number, each waiter's tries of a lock and its sleeps are
/// counted here, and the wakes made. A try the system refuses is followed by a sleep, so none is refused more often
/// than it sleeps. One it grants is the sync lock, the writer lock to append again, or the sync lock under it: three
/// in a round. A wake is made as the sync lock is let go, which a process does at most twice in a round, once taken
/// and found not needed or let go for the writer lock, and once after its sync: `2 * PROCESSES` in all. How many
/// sleeps a waiter makes is the system's: the simulator's ends at any change of the machine, as a real wait may end
/// for nothing, and its clock passes every sleep's bound at one turn in sixteen. It is reported. (Written first: at
/// most two tries and one sleep. Read: a waiter refused 11 times and sleeping as often as the holder's round ran on.)
///
/// The scheduler also moves the clock thirty seconds at one turn in sixteen, whatever runs, so that leases expire;
/// one that falls while a holder is inside the sync lock is the holder stopped there for thirty seconds, which is
/// what the give-up is for. So waiters give up in nearly every order (read with the give-up first built, expecting
/// none: one to three waiters of four in each of the first seventeen seeds). They are counted and reported, not
/// refused; a round tries the lock twice at most, so none gives up more often. What they cost is held all the
/// same: a waiter that gives up and cannot vouch for what lies before its commit appends again, by which time the
/// holder's sync has answered it, and the round is still one sync, the holder's, under the lock. On a system whose
/// clock is time, none is expected (`docs/track.md`'s reading from four processes).
#[test]
fn four_processes_waiting_at_once_for_commits_made_before_are_answered_by_one_sync() {
    const PROCESSES: usize = 4;
    let mut most = Tries::default();
    let (mut most_wakes, mut writer_rounds, mut passed, mut most_passed) = (0, 0, 0, 0);
    let mut most_looked = (0, 0);
    for seed in 0..32_u64 {
        let (machine, maker, newest) = made(4);
        let log = Shared::default();
        let parts: Vec<Part> = (0..4)
            .map(|_| {
                let log = Arc::clone(&log);
                Box::new(move |process: &mut Process| {
                    let mut hold = Hold::join(Watched::new(process, &log), WHICH, LEAST, 1).expect("it is laid out");
                    log.lock().expect("held").waiting.insert(hold.system().me());
                    let durable = hold.sync().expect("it syncs");
                    assert!(durable >= newest, "answered {durable:?}, short of {newest:?}");
                    let me = hold.system().me();
                    log.lock().expect("held").passed.insert(me, hold.passed());
                    let (looks, taken, refused) = hold.vouch_looks();
                    log.lock().expect("held").looked.insert(me, (looks, taken, refused, hold.vouched_waits()));
                }) as Part
            })
            .collect();
        let outcome = schedule::run(&machine, seed, Deaths::None, parts);
        assert_eq!(outcome.finding, None, "seed {seed}");
        let log = log.lock().expect("held");
        let round: Vec<_> = log.syncs.iter().filter(|(who, ..)| log.waiting.contains(who)).collect();
        assert_eq!(
            round.iter().map(|(_, file, held)| (file.as_str(), *held)).collect::<Vec<_>>(),
            [("segment 0", true)],
            "seed {seed}: the round asked {round:?}"
        );
        assert_eq!((log.blocked, log.writer_under_sync, log.writer_waited), (0, 0, 0), "seed {seed}");
        assert!(log.woke_after_every_let_go(), "seed {seed}: a let go of the sync lock woke nobody");
        assert!(log.wakes <= 2 * PROCESSES, "seed {seed}: {} wakes", log.wakes);
        writer_rounds += log.writer_rounds;
        for (who, &times) in &log.passed {
            // A round tries the sync lock twice at most: as it begins, and under the writer lock to append again.
            assert!(times <= 2, "seed {seed}: process {who} gave up {times} times");
            passed += times;
            most_passed = most_passed.max(times);
        }
        most_wakes = most_wakes.max(log.wakes);
        for (who, &all) in &log.tries {
            // The looks to vouch after the round are held apart (D2c): a look takes the writer lock at most once, and
            // is refused it at most twice more than it waits, to be counted among the waiters and as it leaves the
            // record to another or gives up. What is left is the round's.
            let (looks, look_taken, look_refused, look_waits) = log.looked[who];
            assert!(look_taken <= looks, "seed {seed}: process {who} took the lock to vouch {look_taken} times");
            assert!(look_refused <= look_waits + 2 * looks, "seed {seed}: process {who} spun looking to vouch");
            most_looked = most_looked.max((look_refused, look_waits));
            let as_usize = |n: u64| usize::try_from(n).expect("it is small");
            let it = Tries {
                taken: all.taken - as_usize(look_taken),
                refused: all.refused - as_usize(look_refused),
                sleeps: all.sleeps - as_usize(look_waits),
            };
            // A try refused is followed by a sleep, but for the one after which it gave up on the lock.
            let passed = log.passed.get(who).copied().unwrap_or(0) as usize;
            assert!(it.refused <= it.sleeps + passed, "seed {seed}: process {who} spun: {it:?}");
            assert!(it.taken <= 3, "seed {seed}: process {who} took a lock past its round's three: {it:?}");
            most.taken = most.taken.max(it.taken);
            most.refused = most.refused.max(it.refused);
            most.sleeps = most.sleeps.max(it.sleeps);
        }
        drop(maker);
    }
    eprintln!(
        "group_sync: a waiter took a lock at most {} times of 3, was refused at most {} and slept at most {}; at most \
         {most_wakes} wakes in a round, of {}",
        most.taken,
        most.refused,
        most.sleeps,
        2 * PROCESSES
    );
    eprintln!("group_sync: {writer_rounds} of {} waiters took the writer lock in their round", 32 * PROCESSES);
    eprintln!("group_sync: {passed} give-ups of the sync lock in all, at most {most_passed} by a waiter");
    eprintln!(
        "group_sync: a look to vouch was refused the lock at most {} times and waited {}",
        most_looked.0, most_looked.1
    );
}

/// Every sync of the journal and of the data file, of commits, rounds, checkpoints and closes, in every order a
/// seed draws, is made by the process that holds the sync lock, which the system gives one process at a time; it is
/// never waited for in a call, and nobody holding it waits for the writer lock. Three processes each commit and wait
/// three times, and two of them take a checkpoint between. The clock does not jump (`schedule::run_still`): a waiter
/// gives the sync lock up only once its holder has made no progress for a while by the clock, and a jump of thirty
/// seconds while one is refused it is that, whoever holds it; that each holder goes on is what is held here. With the
/// jumps it held on these seeds by their draws, until D2c's looks to vouch, which make calls of their own, moved one.
#[test]
fn every_sync_is_made_under_the_sync_lock_whoever_makes_it() {
    let (mut checkpoints, mut syncs, mut granted) = (0, 0, 0);
    for seed in 0..32_u64 {
        let (machine, maker, _) = made(1);
        drop(maker);
        let log = Shared::default();
        let parts: Vec<Part> = (0..3_u8)
            .map(|nth| {
                let log = Arc::clone(&log);
                Box::new(move |process: &mut Process| {
                    let mut hold = Hold::open(Watched::new(process, &log), WHICH, LEAST).expect("it joins");
                    for n in 0..3_u8 {
                        let key = [nth, n];
                        hold.transact(|db| db.put(b"t", &key, &[n; 64]).map(|_| ())).expect("it is committed");
                        hold.sync().expect("it syncs");
                        if n == 1 && nth < 2 {
                            let _ = hold.checkpoint().expect("it checkpoints");
                        }
                    }
                    assert_eq!(hold.passed(), 0, "a holder that went on was passed");
                }) as Part
            })
            .collect();
        let outcome = schedule::run_still(&machine, seed, Deaths::None, parts);
        assert_eq!(outcome.finding, None, "seed {seed}");
        let log = log.lock().expect("held");
        let outside: Vec<_> = log.syncs.iter().filter(|(.., held)| !held).collect();
        assert_eq!(outside, Vec::<&(u64, String, bool)>::new(), "seed {seed}: synced without the lock");
        assert_eq!((log.blocked, log.writer_under_sync), (0, 0), "seed {seed}");
        assert!(log.woke_after_every_let_go(), "seed {seed}: a let go of the sync lock woke nobody");
        checkpoints += log.syncs.iter().filter(|(_, file, _)| file == "data").count();
        syncs += log.syncs.len();
        granted += log.granted_in_checkpoints;
    }
    // That the checkpoints synced the data file, and the test is not empty; and that the writer lock was given another
    // process while a checkpoint held the sync lock past its sync of the data file, which is why a checkpoint holds
    // no writer lock.
    assert!(checkpoints > 0, "no checkpoint synced the data file");
    assert!(granted > 0, "no process took the writer lock while a checkpoint held the sync lock");
    eprintln!(
        "group_sync: 32 orders, {syncs} syncs, {checkpoints} of the data file, every one under the sync lock; the \
         writer lock taken by another {granted} times while a checkpoint held it"
    );
}

/// A process that takes the sync lock after another's sync covered the commit it waits for syncs nothing, though a
/// commit was made since: it looks again under the lock. As it calls for the lock, another process syncs everything
/// committed and commits once more. Written before it was read: no sync of its own.
#[test]
fn a_waiter_that_takes_the_lock_after_another_s_sync_covered_its_commit_syncs_nothing() {
    let machine = Machine::new();
    let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    maker.sync().expect("what making wrote is synced");
    let log = Shared::default();
    let mut process = machine.process();
    let mut waiter = Hold::join(Watched::new(&mut process, &log), WHICH, LEAST, 1).expect("it is laid out");
    let (first, ()) = maker.transact(|db| db.put(b"t", b"a", b"1").map(|_| ())).expect("it is committed");
    *waiter.system().hook.borrow_mut() = Some((
        0,
        Box::new(move || {
            assert_eq!(maker.sync(), Ok(first), "the other's sync covers the commit");
            maker.transact(|db| db.put(b"t", b"b", b"2").map(|_| ())).expect("it is committed");
        }),
    ));
    let durable = waiter.sync().expect("it syncs");
    assert_eq!(durable, first);
    let log = log.lock().expect("held");
    assert_eq!(log.syncs, Vec::new(), "it synced for a commit made after the one it waited for");
    assert!(log.woke_after_every_let_go(), "a let go of the sync lock woke nobody");
}

/// A process that recovers a session whose sync failed, with the others attached, syncs the journal under the sync
/// lock, its own sync and the new epoch's both.
#[test]
fn a_recovery_and_the_epoch_it_begins_sync_under_the_sync_lock() {
    let machine = Machine::new();
    let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    maker.transact(|db| db.put(b"t", b"a", &[1; 300]).map(|_| ())).expect("it is committed");
    maker.sync().expect("it syncs");
    let log = Shared::default();
    let mut process = machine.process();
    let mut recovers = Hold::join(Watched::new(&mut process, &log), WHICH, LEAST, 1).expect("it is laid out");
    for n in 0..3_u8 {
        maker.transact(|db| db.put(b"t", &[b'b' + n], &[n; 300]).map(|_| ())).expect("it is committed");
    }
    machine.sync_as(Syncing::AsLinux);
    machine.refuse_next_sync(Name::Segment(0));
    assert_eq!(maker.sync(), Err(Error::Poisoned));
    machine.sync_as(Syncing::Refused);
    recovers.recover().expect("it recovers");
    let log = log.lock().expect("held");
    let journal: Vec<_> = log.syncs.iter().filter(|(_, file, _)| file.starts_with("segment")).collect();
    assert!(journal.len() >= 2, "the recovery's sync and its epoch's: {:?}", log.syncs);
    assert!(log.syncs.iter().all(|(.., held)| *held), "synced without the lock: {:?}", log.syncs);
    assert!(log.woke_after_every_let_go(), "a let go of the sync lock woke nobody");
}

/// A process that opens after one was killed, and finds nobody, recovers, and begins its epoch at its first write; a
/// commit of several records whose append the system refuses after a part zeroes the part; and the zeros are synced
/// as it closes. Each of those
/// syncs of the journal is made under the sync lock.
#[test]
fn an_opener_after_a_death_begins_its_epoch_and_syncs_what_it_zeroed_under_the_sync_lock() {
    let machine = Machine::new();
    let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    maker.transact(|db| db.put(b"t", b"a", &[1; 300]).map(|_| ())).expect("it is committed");
    // It dies between calls: nothing of it runs after, its closing included.
    machine.kill(maker.system().me());
    for (lock, of) in machine.held_by_the_dead() {
        machine.let_go(lock, of);
    }
    std::mem::forget(maker);
    let log = Shared::default();
    let mut process = machine.process();
    {
        let mut opener = Hold::open(Watched::new(&mut process, &log), WHICH, LEAST).expect("it recovers");
        opener.transact(|db| db.put(b"t", b"b", b"2").map(|_| ())).expect("it is committed");
        opener.sync().expect("it syncs");
        // A commit of several records, whose append the system refuses at a call of the journal's: from the first
        // call on, until one is refused after a part was appended, which giving the commit up zeroes.
        for after in 0..64 {
            machine.refuse_after(|name| matches!(name, Name::Segment(_)), Some(after));
            let refused = opener
                .transact(|db| (0..2_500_u32).try_for_each(|n| db.put(b"t", &n.to_be_bytes(), &[1; 1000]).map(|_| ())));
            machine.refuse_after(|_| false, None);
            assert!(refused.is_err(), "refused after {after}: the commit was made");
            if opener.journal().has_zeros_unsynced() {
                break;
            }
        }
        assert!(opener.journal().has_zeros_unsynced(), "no refusal left a part to zero");
        // Every commit is durable, so the close makes no round, and syncs the zeros alone; it takes no checkpoint, as
        // one that wrote nothing.
        opener.close(false);
    }
    let log = log.lock().expect("held");
    let journal = log.syncs.iter().filter(|(_, file, _)| file.starts_with("segment")).count();
    // Written before it was read: the epoch's, the round's, and the zeros' as it closes.
    assert_eq!(journal, 3, "{:?}", log.syncs);
    assert!(log.syncs.iter().all(|(.., held)| *held), "synced without the lock: {:?}", log.syncs);
    assert!(log.woke_after_every_let_go(), "a let go of the sync lock woke nobody");
}

/// A wait for a commit is answered once the durable number has come to that commit, though commits were made after
/// it: it is not made to wait for the newest. A sync by another covers the waiter's commit, and another commit
/// follows. Written before it was read: no sync of its own, and its commit answered.
#[test]
fn a_wait_for_a_commit_another_s_sync_covered_is_answered_though_commits_followed() {
    let machine = Machine::new();
    let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    maker.sync().expect("what making wrote is synced");
    let log = Shared::default();
    let mut process = machine.process();
    let mut waiter = Hold::join(Watched::new(&mut process, &log), WHICH, LEAST, 1).expect("it is laid out");
    let (mine, ()) = waiter.transact(|db| db.put(b"t", b"a", b"1").map(|_| ())).expect("it is committed");
    assert_eq!(maker.sync(), Ok(mine), "the other's sync covers it");
    let (after, ()) = maker.transact(|db| db.put(b"t", b"b", b"2").map(|_| ())).expect("it is committed");
    assert!(after > mine);
    log.lock().expect("held").syncs.clear();
    assert_eq!(waiter.sync_to(mine), Ok(mine));
    let log = log.lock().expect("held");
    assert_eq!(log.syncs, Vec::new(), "it synced for a commit made after the one it waited for");
    assert!(log.woke_after_every_let_go(), "a let go woke nobody");
}

/// A checkpoint's sync of its record notes everything committed, and commits made while it held the sync lock for
/// the data file, or while its record waited for the writer lock, are answered by it: they do not wait behind it for
/// nothing and sync again. Another process commits as the checkpoint calls for the sync lock the second time, for
/// its record. Written before it was read: that commit durable as the checkpoint returns.
#[test]
fn a_checkpoint_s_record_sync_answers_what_was_committed_while_it_waited() {
    let machine = Machine::new();
    let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    maker.sync().expect("what making wrote is synced");
    let log = Shared::default();
    let mut process = machine.process();
    let mut checkpoints = Hold::join(Watched::new(&mut process, &log), WHICH, LEAST, 1).expect("it is laid out");
    for n in 0..4_u8 {
        checkpoints.transact(|db| db.put(b"t", &[n], &[n; 300]).map(|_| ())).expect("it is committed");
    }
    let committed: Rc<Cell<Option<Seq>>> = Rc::default();
    let noted = Rc::clone(&committed);
    *checkpoints.system().hook.borrow_mut() = Some((
        1,
        Box::new(move || {
            let (seq, ()) = maker.transact(|db| db.put(b"t", b"z", b"9").map(|_| ())).expect("it is committed");
            noted.set(Some(seq));
        }),
    ));
    assert!(checkpoints.checkpoint().expect("it checkpoints").is_some(), "there was something to checkpoint");
    let made = committed.get().expect("another committed as the record called for the lock");
    assert_eq!(checkpoints.lock_file().durable(), made, "the record's sync left the commit made while it waited");
    assert!(log.lock().expect("held").woke_after_every_let_go(), "a let go woke nobody");
}

/// Commits made while another process's sync of the journal is in the drive are answered by the next one sync: the
/// holder's sync noted what was committed as it began and covers none of them, and the first of their waiters to take
/// the lock syncs everything committed, so the other finds its commit durable and syncs nothing. Two processes commit
/// as the holder syncs, and each waits for its own commit after the holder's sync returns. Written before it was read:
/// the holder's one sync, of segment 0; then one sync between the two waiters, the first's, and none of the second's.
#[test]
fn commits_made_during_a_sync_are_answered_by_the_next_one_sync() {
    let machine = Machine::new();
    let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    maker.sync().expect("what making wrote is synced");
    drop(maker);
    let log = Shared::default();
    let (mut zero, mut one, mut two) = (machine.process(), machine.process(), machine.process());
    let mut holder = Hold::join(Watched::new(&mut zero, &log), WHICH, LEAST, 1).expect("it is laid out");
    let first = Rc::new(RefCell::new(Hold::join(Watched::new(&mut one, &log), WHICH, LEAST, 1).expect("laid out")));
    let second = Rc::new(RefCell::new(Hold::join(Watched::new(&mut two, &log), WHICH, LEAST, 1).expect("laid out")));
    let (held, ()) = holder.transact(|db| db.put(b"t", b"a", b"1").map(|_| ())).expect("it is committed");
    let made: Rc<Cell<Option<(Seq, Seq)>>> = Rc::default();
    let (one_of, two_of, noted) = (Rc::clone(&first), Rc::clone(&second), Rc::clone(&made));
    *holder.system().during.borrow_mut() = Some(Box::new(move || {
        let (x, ()) = one_of.borrow_mut().transact(|db| db.put(b"t", b"x", b"2").map(|_| ())).expect("committed");
        let (y, ()) = two_of.borrow_mut().transact(|db| db.put(b"t", b"y", b"3").map(|_| ())).expect("committed");
        noted.set(Some((x, y)));
    }));
    log.lock().expect("held").syncs.clear();
    assert_eq!(holder.sync(), Ok(held), "the holder's sync covers what it noted, and no commit made during it");
    let (x, y) = made.get().expect("they committed as the holder synced");
    assert!(held < x && x < y);
    let me = |hold: &Rc<RefCell<Hold<Watched<'_>>>>| hold.borrow_mut().system().me();
    let segment =
        |log: &Log, of: u64| log.syncs.iter().filter(|(by, file, _)| *by == of && file.starts_with("segment")).count();
    assert_eq!(segment(&log.lock().expect("held"), holder.system().me()), 1, "the holder's own sync");
    log.lock().expect("held").syncs.clear();
    assert_eq!(first.borrow_mut().sync_to(x), Ok(y), "its sync noted everything committed, the other's commit too");
    assert_eq!(second.borrow_mut().sync_to(y), Ok(y), "the first's sync covered its commit");
    let log = log.lock().expect("held");
    assert_eq!(segment(&log, me(&first)), 1, "{:?}", log.syncs);
    assert_eq!(segment(&log, me(&second)), 0, "it synced for a commit another's sync covered: {:?}", log.syncs);
    assert_eq!(log.syncs.len(), 1, "one sync between them: {:?}", log.syncs);
    assert!(log.syncs.iter().all(|(.., held)| *held), "synced without the lock: {:?}", log.syncs);
    assert!(log.woke_after_every_let_go(), "a let go woke nobody");
}

/// A process that holds the sync lock and makes no progress, stopped while it holds it, keeps nobody from durability
/// (`durable.one-sync-at-a-time-past-a-stopped-holder`): a waiter that has found it held for a second of the system's
/// clock with the durable number unmoved gives up on the lock, and syncs without it what it would have synced under
/// it. Another process holds the lock and never lets it go.
///
/// Written before it was read: a waiter for another's commits, refused at its first try and sleeping its tenth of a
/// second ten times, a second of the clock, then one sync of segment 0 without the lock that answers it, one
/// give-up. Read: two give-ups, since the commits were made before it joined, and a process vouches for no record
/// written before it opened: it gives up, appends again under the writer lock, and finds the lock held there too.
/// It waited a second second there, holding the writer lock, so that nobody could commit (the reviewer, on #350):
/// the count now goes on from the first try of the request, and under the writer lock it passes the same holder at
/// its first try. So there are three cases, by what the waiter waits for. Commits made before it joined: two
/// give-ups, ten sleeps, one second (written so after the reviewer's probe). Its own commit: one, ten, one second (written so before it
/// was read). Another's commit made after it joined, which it vouches for: one, ten, one second (read so first,
/// the case having been meant as the one before).
#[test]
fn a_holder_of_the_sync_lock_that_makes_no_progress_is_passed_after_a_second_of_the_clock() {
    let (machine, mut maker, before) = made(3);
    let mut stopped = machine.process();
    assert_eq!(stopped.lock(Lock::Sync, How::Exclusive, false), Ok(true), "it holds the sync lock and stops");
    let log = Shared::default();
    let mut process = machine.process();
    let mut waiter = Hold::join(Watched::new(&mut process, &log), WHICH, LEAST, 1).expect("it is laid out");
    log.lock().expect("held").waiting.insert(waiter.system().me());
    let me = waiter.system().me();
    let case = |waiter: &mut Hold<Watched<'_>>, what: &str, seq: Seq, give_ups: u64, within: (u64, u64)| {
        log.lock().expect("held").syncs.clear();
        let (passed, sleeps) = (waiter.passed(), log.lock().expect("held").tries.get(&me).map_or(0, |it| it.sleeps));
        let began = waiter.system().now();
        assert_eq!(waiter.sync_to(seq), Ok(seq), "{what}: it is answered past the holder");
        let took = waiter.system().now() - began;
        let log = log.lock().expect("held");
        let slept = log.tries[&me].sleeps - sleeps;
        eprintln!("group_sync: {what}: {took} ms of the clock, {slept} sleeps, syncs {:?}", log.syncs);
        assert_eq!((waiter.passed() - passed, slept), (give_ups, 10), "{what}");
        assert!((within.0..within.1).contains(&took), "{what}: {took} ms");
        let syncs: Vec<_> = log.syncs.iter().map(|(_, file, held)| (file.as_str(), *held)).collect();
        assert_eq!(syncs, [("segment 0", false)], "{what}");
    };
    case(&mut waiter, "commits made before it joined", before, 2, (1_000, 1_100));
    let (own, ()) = waiter.transact(|db| db.put(b"t", b"own", b"1").map(|_| ())).expect("it is committed");
    case(&mut waiter, "its own commit", own, 1, (1_000, 1_100));
    let (after, ()) = maker.transact(|db| db.put(b"t", b"after", b"2").map(|_| ())).expect("it is committed");
    case(&mut waiter, "another's commit made after it joined", after, 1, (1_000, 1_100));
    drop((maker, stopped));
}

/// The second is counted from the durable number as the lock was first refused, and again from any rise of it: a
/// holder whose syncs raise it makes progress, and is not passed. A checkpoint, which takes the sync lock whatever
/// the durable number is, finds it held by one that never lets it go; as it calls for it the fourth time, another
/// process commits and syncs, passing the same holder, which takes a second of the clock, and raises the number.
/// Written before it was read: the checkpoint's sync of the data file after its thirteenth sleep, three before the
/// rise and ten after; counted from its first refusal alone it would be after its third. Read: after its fourteenth.
/// The other's sync bumps the wake word inside the checkpoint's try, after it read the word, so the sleep that
/// follows ends at once and the clock does not move: three, one the wake ended, and ten.
#[test]
fn the_second_before_a_holder_is_passed_is_counted_again_when_the_durable_number_rises() {
    let (machine, mut maker, _) = made(3);
    maker.sync().expect("what was committed is synced");
    let mut stopped = machine.process();
    assert_eq!(stopped.lock(Lock::Sync, How::Exclusive, false), Ok(true), "it holds the sync lock and stops");
    let log = Shared::default();
    let mut process = machine.process();
    let mut checkpoints = Hold::join(Watched::new(&mut process, &log), WHICH, LEAST, 1).expect("it is laid out");
    for n in 0..3_u8 {
        checkpoints.transact(|db| db.put(b"t", &[b'c', n], &[n; 300]).map(|_| ())).expect("it is committed");
    }
    log.lock().expect("held").waiting.insert(checkpoints.system().me());
    let raised: Rc<Cell<Option<Seq>>> = Rc::default();
    let noted = Rc::clone(&raised);
    *checkpoints.system().hook.borrow_mut() = Some((
        3,
        Box::new(move || {
            maker.transact(|db| db.put(b"t", b"z", b"9").map(|_| ())).expect("it is committed");
            noted.set(Some(maker.sync().expect("it syncs past the holder")));
            assert_eq!(maker.passed(), 1, "the other passed the holder");
        }),
    ));
    let _ = checkpoints.checkpoint().expect("it checkpoints");
    assert!(raised.get().is_some(), "the other raised the number as the checkpoint tried the lock");
    let log = log.lock().expect("held");
    let data = log.syncs.iter().position(|(_, file, _)| file == "data").expect("the checkpoint synced the data file");
    eprintln!(
        "group_sync: the checkpoint synced the data file after {} sleeps, passed {} times; syncs {:?}",
        log.slept_before[data],
        checkpoints.passed(),
        log.syncs
    );
    assert!(!log.syncs[data].2, "past the holder, without the lock");
    assert_eq!(log.slept_before[data], 14, "three sleeps before the rise, one a wake ended, and ten after");
    drop(stopped);
}
