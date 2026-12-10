//! One sync at a time across processes (D3b, `durable.one-sync-at-a-time`, `docs/design.md`, Group sync). Every
//! sync of the journal or the data file is made by the process that holds the sync lock; the lock is only tried,
//! never waited for in a call; nobody holding it waits for the writer lock; and processes that wait at once for
//! commits made before them are answered by one sync between them. Each process of the simulated machine runs in an
//! order a seed draws, and its every call for a lock and every sync is logged by a wrapper of its system.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use hardwood_format::seq::Seq;
use hardwood_kernel::commit::Hold;
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::{Fault, File, How, Lock, System};
use hardwood_sim::machine::{Machine, Process};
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
    /// Processes that have begun the round being counted.
    waiting: BTreeSet<u64>,
    /// Calls for the sync lock that would have waited in the call.
    blocked: usize,
    /// Calls for the writer lock, waiting, by a process holding the sync lock.
    writer_under_sync: usize,
}

type Shared = Arc<Mutex<Log>>;

/// A process whose calls for locks and syncs are logged.
struct Watched<'p> {
    process: &'p mut Process,
    log: Shared,
}

/// A file of that process: the data file, or a segment by its number.
struct Of {
    file: <Process as System>::File,
    name: String,
    me: u64,
    log: Shared,
}

impl File for Of {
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
            log.syncs.push((self.me, self.name.clone(), held));
        }
        self.file.sync()
    }

    fn syncs(&self) -> bool {
        self.file.syncs()
    }
}

impl Watched<'_> {
    fn of(&self, file: <Process as System>::File, name: String) -> Of {
        Of { file, name, me: self.process.me(), log: Arc::clone(&self.log) }
    }
}

impl System for Watched<'_> {
    type File = Of;
    type Shared = <Process as System>::Shared;

    fn data(&mut self) -> Result<Of, Fault> {
        let file = self.process.data()?;
        Ok(self.of(file, "data".into()))
    }

    fn segments(&self) -> Result<Vec<u64>, Fault> {
        self.process.segments()
    }

    fn segment(&mut self, number: u64, make: bool) -> Result<Option<Of>, Fault> {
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
            if which == Lock::Sync && wait {
                log.blocked += 1;
            }
            if which == Lock::Writer && wait && log.holder == Some(me) {
                log.writer_under_sync += 1;
            }
        }
        let taken = self.process.lock(which, how, wait)?;
        if which == Lock::Sync && taken {
            let mut log = self.log.lock().expect("held");
            assert_eq!(log.holder, None, "the system gave the sync lock to {me} while {:?} held it", log.holder);
            log.holder = Some(me);
        }
        Ok(taken)
    }

    fn unlock(&mut self, which: Lock) -> Result<(), Fault> {
        if which == Lock::Sync {
            self.log.lock().expect("held").holder = None;
        }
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
#[test]
fn four_processes_waiting_at_once_for_commits_made_before_are_answered_by_one_sync() {
    for seed in 0..32_u64 {
        let (machine, maker, newest) = made(4);
        let log = Shared::default();
        let parts: Vec<Part> = (0..4)
            .map(|_| {
                let log = Arc::clone(&log);
                Box::new(move |process: &mut Process| {
                    let watched = Watched { process, log: Arc::clone(&log) };
                    let mut hold = Hold::join(watched, WHICH, LEAST, 1).expect("it is laid out");
                    log.lock().expect("held").waiting.insert(hold.system().me());
                    let durable = hold.sync().expect("it syncs");
                    assert!(durable >= newest, "answered {durable:?}, short of {newest:?}");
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
        assert_eq!((log.blocked, log.writer_under_sync), (0, 0), "seed {seed}");
        drop(maker);
    }
}

/// Every sync of the journal and of the data file, of commits, rounds, checkpoints and closes, in every order a
/// seed draws, is made by the process that holds the sync lock, which the system gives one process at a time; it is
/// never waited for in a call, and nobody holding it waits for the writer lock. Three processes each commit and wait
/// three times, and two of them take a checkpoint between.
#[test]
fn every_sync_is_made_under_the_sync_lock_whoever_makes_it() {
    let (mut checkpoints, mut syncs) = (0, 0);
    for seed in 0..32_u64 {
        let (machine, maker, _) = made(1);
        drop(maker);
        let log = Shared::default();
        let parts: Vec<Part> = (0..3_u8)
            .map(|nth| {
                let log = Arc::clone(&log);
                Box::new(move |process: &mut Process| {
                    let watched = Watched { process, log };
                    let mut hold = Hold::open(watched, WHICH, LEAST).expect("it joins");
                    for n in 0..3_u8 {
                        let key = [nth, n];
                        hold.transact(|db| db.put(b"t", &key, &[n; 64]).map(|_| ())).expect("it is committed");
                        hold.sync().expect("it syncs");
                        if n == 1 && nth < 2 {
                            let _ = hold.checkpoint().expect("it checkpoints");
                        }
                    }
                }) as Part
            })
            .collect();
        let outcome = schedule::run(&machine, seed, Deaths::None, parts);
        assert_eq!(outcome.finding, None, "seed {seed}");
        let log = log.lock().expect("held");
        let outside: Vec<_> = log.syncs.iter().filter(|(.., held)| !held).collect();
        assert_eq!(outside, Vec::<&(u64, String, bool)>::new(), "seed {seed}: synced without the lock");
        assert_eq!((log.blocked, log.writer_under_sync), (0, 0), "seed {seed}");
        checkpoints += log.syncs.iter().filter(|(_, file, _)| file == "data").count();
        syncs += log.syncs.len();
    }
    // That the checkpoints synced the data file, and the test is not empty.
    assert!(checkpoints > 0, "no checkpoint synced the data file");
    eprintln!("group_sync: 32 orders, {syncs} syncs, {checkpoints} of the data file, every one under the sync lock");
}
