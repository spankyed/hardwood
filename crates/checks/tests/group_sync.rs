//! One sync at a time across processes (`durable.one-sync-at-a-time`), over drawn runs: three processes each commit,
//! wait for durability and take checkpoints as a seed draws, in an order the seed draws, and one may die at any call.
//! Every sync of the journal and of the data file is made by the process that holds the sync lock, which no process
//! waits for in a call, and nobody holding it waits for the writer lock; whoever lets it go wakes the word after; no
//! waiter spins. And the machine then loses power: every commit a process was answered was durable is there after.
//! Processes that wait at once for commits made before them, two to four of them, are answered by one sync.
//!
//! The wrapper that logs each process's calls for locks, its syncs, its sleeps and its wakes is the kernel's own
//! check's (`crates/kernel/tests/group_sync.rs`), without its hook.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use hardwood_checks::Drawn;
use hardwood_format::seq::Seq;
use hardwood_kernel::commit::Hold;
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::{Fault, File, How, Lock, System};
use hardwood_kernel::tree::At;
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
    /// Processes that have begun the round being counted, or are waiting for durability now.
    waiting: BTreeSet<u64>,
    /// Every process of the run.
    ever: BTreeSet<u64>,
    /// How many times the sync lock was taken, and so the number of the hold now, counted from one.
    holds: u64,
    /// Processes taking a checkpoint: what they sync under the lock is the checkpoint's, not a round's.
    checkpointing: BTreeSet<u64>,
    /// The holds of the sync lock that synced a segment for a round, not a checkpoint, and whose each was.
    rounds: BTreeMap<u64, u64>,
    /// Each wait for durability answered: whose, and the rounds that synced the journal among the holds begun after
    /// it began, each by its hold and whose it was.
    waits: Vec<(u64, Vec<(u64, u64)>)>,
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
    /// Processes that let the sync lock go and have not woken the word since.
    owed: BTreeSet<u64>,
    /// Calls made by a process that owed a wake: a let go of the sync lock not followed by one.
    unwoken: usize,
}

impl Log {
    /// Every let go of the sync lock was followed by a wake, before its process made any other call for a lock or a
    /// sleep, and before it ended.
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

/// A process whose calls for locks and syncs are logged, and that may be slow: before each try of the sync lock it
/// takes `slow` turns of the machine's, as one the system set aside between its look at the durable number and its
/// try would, while the others run.
struct Watched<'p> {
    process: &'p mut Process,
    log: Shared,
    slow: u64,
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
            if held && self.name.starts_with("segment") && !log.checkpointing.contains(&self.me) {
                let hold = log.holds;
                log.rounds.insert(hold, self.me);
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
        Watched { process, log: Arc::clone(log), slow: 0 }
    }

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
        if which == Lock::Sync && !wait {
            for _ in 0..self.slow {
                self.process.now();
            }
        }
        let taken = self.process.lock(which, how, wait)?;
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
            // A holder that died let the lock go with it, as the system does: it no longer holds it.
            if log.holder.is_some_and(|holder| !self.process.machine().is_alive(holder)) {
                log.holder = None;
            }
            assert_eq!(log.holder, None, "the system gave the sync lock to {me} while {:?} held it", log.holder);
            log.holder = Some(me);
            log.holds += 1;
        }
        Ok(taken)
    }

    fn unlock(&mut self, which: Lock) -> Result<(), Fault> {
        self.process.unlock(which)?;
        if which == Lock::Sync {
            let mut log = self.log.lock().expect("held");
            log.holder = None;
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

/// Whether a wait's own rounds were more than it needed: more than one, or one begun after a living process's round
/// that began after the wait did. A round notes everything committed as it begins, so that one covered the wait's
/// commit, and the waiter, taking the lock after it, looks again under it and syncs nothing. A round of a process that
/// died may have published nothing, and covers nothing here.
fn synced_again(who: u64, rounds: &[(u64, u64)], dead: &BTreeSet<u64>) -> Option<String> {
    let own: Vec<u64> = rounds.iter().filter(|(_, holder)| *holder == who).map(|(hold, _)| *hold).collect();
    let first_living = rounds.iter().find(|(_, holder)| *holder != who && !dead.contains(holder));
    match (own.as_slice(), first_living) {
        ([], _) => None,
        ([one], Some((covering, holder))) if covering < one => Some(format!(
            "process {who} synced in hold {one}, after process {holder}'s round in hold {covering} began after its wait \
             did: {rounds:?}"
        )),
        ([_], _) => None,
        _ => Some(format!("process {who} made {} rounds in one wait: {rounds:?}", own.len())),
    }
}

/// A database made and its making synced, by a process that is gone: the machine.
fn made() -> Machine {
    let machine = Machine::new();
    let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    maker.sync().expect("what making wrote is synced");
    machine
}

/// What the processes of a run committed, and the newest commit any of them was answered was durable.
#[derive(Default)]
struct Made {
    commits: Vec<(Seq, Vec<u8>, Vec<u8>)>,
    promised: Seq,
}

/// Drawn runs of three processes, one of which may die at any call: each commits two to seven times, waits for
/// durability after about half of them, and takes a checkpoint now and then. Every sync, of a segment or of the data
/// file, is made by the holder of the sync lock; no call for it waits, nor does one for the writer lock under it;
/// every let go of it is followed by a wake before its process's next call for a lock or a sleep, but a process's that
/// died first; a waiter is refused a lock no more often than it sleeps, and once more if it died. Then the machine
/// loses power, and a process that opens after finds every commit at or before the newest any process was answered
/// was durable.
// holds: durable.one-sync-at-a-time
#[test]
fn drawn_runs_with_deaths_sync_one_at_a_time_and_lose_nothing_answered_durable() {
    let (mut syncs, mut data, mut died, mut answered, mut most_rounds, mut two) = (0, 0, 0, 0, 0, 0);
    for seed in 0..48_u64 {
        let machine = made();
        let log = Shared::default();
        let made_by = Arc::new(Mutex::new(Made::default()));
        let parts: Vec<Part> = (0..3_u8)
            .map(|nth| {
                let (log, made_by) = (Arc::clone(&log), Arc::clone(&made_by));
                Box::new(move |process: &mut Process| {
                    let mut drawn = Drawn::new(seed.wrapping_mul(7) ^ u64::from(nth));
                    let mut watched = Watched::new(process, &log);
                    watched.slow = if drawn.once_in(2) { drawn.below(40) } else { 0 };
                    let mut hold = Hold::open(watched, WHICH, LEAST).expect("it joins");
                    let me = hold.system().me();
                    log.lock().expect("held").ever.insert(me);
                    for n in 0..2 + drawn.below(6) as u8 {
                        let (key, value) = (vec![nth, n], vec![seed as u8 ^ nth ^ n; 1 + drawn.below(300) as usize]);
                        let (seq, ()) =
                            hold.transact(|db| db.put(b"t", &key, &value).map(|_| ())).expect("it is committed");
                        made_by.lock().expect("held").commits.push((seq, key, value));
                        if drawn.once_in(2) {
                            // Counted as waiting for durability while it does: its tries and its calls for the
                            // writer lock, which a commit waits for and a wait must not.
                            let began = {
                                let mut log = log.lock().expect("held");
                                log.waiting.insert(me);
                                log.holds
                            };
                            let durable = hold.sync().expect("it syncs");
                            let mut log = log.lock().expect("held");
                            log.waiting.remove(&me);
                            let rounds = log.rounds.range(began + 1..).map(|(hold, who)| (*hold, *who)).collect();
                            log.waits.push((me, rounds));
                            drop(log);
                            assert!(durable >= seq, "process {nth} was answered {durable:?} for {seq:?}");
                            let mut made_by = made_by.lock().expect("held");
                            made_by.promised = made_by.promised.max(durable);
                        }
                        if drawn.once_in(5) {
                            log.lock().expect("held").checkpointing.insert(me);
                            let _ = hold.checkpoint().expect("it checkpoints");
                            log.lock().expect("held").checkpointing.remove(&me);
                        }
                    }
                }) as Part
            })
            .collect();
        let outcome = schedule::run(&machine, seed, Deaths::OneIn { one_in: 300, most: 1 }, parts);
        assert_eq!(outcome.finding, None, "seed {seed}");
        let log = log.lock().expect("held");
        let dead: BTreeSet<u64> = log.ever.iter().copied().filter(|who| !machine.is_alive(*who)).collect();
        died += dead.len();
        let outside: Vec<_> = log.syncs.iter().filter(|(.., held)| !held).collect();
        assert_eq!(outside, Vec::<&(u64, String, bool)>::new(), "seed {seed}: synced without the sync lock");
        assert_eq!((log.blocked, log.writer_under_sync, log.writer_waited), (0, 0, 0), "seed {seed}");
        assert_eq!(log.unwoken, 0, "seed {seed}: a call came between a let go of the sync lock and its wake");
        assert!(log.owed.is_subset(&dead), "seed {seed}: {:?} let the sync lock go and woke nobody", log.owed);
        for (who, &it) in &log.tries {
            let past = usize::from(dead.contains(who));
            assert!(it.refused <= it.sleeps + past, "seed {seed}: process {who} spun: {it:?}");
        }
        for (who, rounds) in &log.waits {
            if let Some(again) = synced_again(*who, rounds, &dead) {
                panic!("seed {seed}: {again}");
            }
            most_rounds = most_rounds.max(rounds.len());
            two += usize::from(rounds.len() >= 2);
        }
        syncs += log.syncs.len();
        data += log.syncs.iter().filter(|(_, file, _)| file == "data").count();
        drop(log);
        // The power goes, and what a crash may leave is left: every commit answered durable is there.
        machine.restart(seed);
        let mut hold = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
        let made_by = made_by.lock().expect("held");
        let mut reader = hold.read().expect("it starts");
        for (seq, key, value) in made_by.commits.iter().filter(|(seq, ..)| *seq <= made_by.promised) {
            let read = reader.read(|db| db.get(At::Newest, b"t", key).map(|found| found.map(|bytes| bytes.to_vec())));
            assert_eq!(
                read,
                Ok(Some(value.clone())),
                "seed {seed}: {seq:?} was answered durable by {:?}",
                made_by.promised
            );
            answered += 1;
        }
    }
    assert!(died > 0 && data > 0 && answered > 0, "{died} deaths, {data} syncs of the data file, {answered} answered");
    eprintln!("group_sync: a wait saw at most {most_rounds} rounds sync the journal, {two} waits saw two or more");
    eprintln!(
        "group_sync: 48 runs, {syncs} syncs ({data} of the data file) under the lock, {died} deaths, {answered} commits answered durable kept"
    );
}

/// Two to four processes open and wait at once for commits another made, in every order a seed draws: one sync of
/// the journal answers them all, made under the sync lock, and no call for a lock waits. The kernel's four-waiter
/// round, with the number of waiters drawn.
// holds: durable.one-sync-at-a-time
#[test]
fn two_to_four_waiting_at_once_for_commits_made_before_are_answered_by_one_sync() {
    for seed in 0..48_u64 {
        let waiters = 2 + (seed % 3) as usize;
        let machine = Machine::new();
        let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        maker.sync().expect("what making wrote is synced");
        let mut newest = Seq::NONE;
        for n in 0..1 + (seed % 5) as u8 {
            (newest, ()) = maker.transact(|db| db.put(b"t", &[n], &[n; 64]).map(|_| ())).expect("it is committed");
        }
        let log = Shared::default();
        let parts: Vec<Part> = (0..waiters)
            .map(|_| {
                let log = Arc::clone(&log);
                Box::new(move |process: &mut Process| {
                    let mut hold = Hold::join(Watched::new(process, &log), WHICH, LEAST, 1).expect("it is laid out");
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
        let synced: Vec<_> = round.iter().map(|(_, file, held)| (file.as_str(), *held)).collect();
        assert_eq!(synced, [("segment 0", true)], "seed {seed}, {waiters} waiters: the round asked {round:?}");
        assert_eq!((log.blocked, log.writer_under_sync, log.writer_waited), (0, 0, 0), "seed {seed}");
        assert!(log.woke_after_every_let_go(), "seed {seed}: a let go of the sync lock woke nobody");
        drop(maker);
    }
}

/// A slow waiter beside a process that keeps syncing and one that keeps committing, in every order a seed draws: the
/// waiter looks at the durable number, is set aside before its try of the sync lock while the other syncs everything
/// committed and the third commits again, and then takes the lock. It looks again under the lock and syncs nothing:
/// each of its waits is answered by one round, its own or the other's, among those begun after it began.
// holds: durable.one-sync-at-a-time
#[test]
fn a_slow_waiter_whose_commit_another_s_round_covered_syncs_nothing_of_its_own() {
    let mut covered = 0;
    for seed in 0..200_u64 {
        let machine = made();
        let log = Shared::default();
        let roles: [(u64, u8); 3] = [(60, 0), (0, 1), (0, 2)];
        let parts: Vec<Part> = roles
            .into_iter()
            .map(|(slow, role)| {
                let log = Arc::clone(&log);
                Box::new(move |process: &mut Process| {
                    let mut watched = Watched::new(process, &log);
                    watched.slow = slow;
                    let mut hold = Hold::open(watched, WHICH, LEAST).expect("it joins");
                    let me = hold.system().me();
                    for n in 0..6_u8 {
                        match role {
                            // The slow waiter: commits, and waits for it.
                            0 => {
                                let (seq, ()) = hold
                                    .transact(|db| db.put(b"w", &[n], &[n; 64]).map(|_| ()))
                                    .expect("it is committed");
                                let began = {
                                    let mut log = log.lock().expect("held");
                                    log.waiting.insert(me);
                                    log.holds
                                };
                                assert!(hold.sync().expect("it syncs") >= seq);
                                let mut log = log.lock().expect("held");
                                log.waiting.remove(&me);
                                let rounds = log.rounds.range(began + 1..).map(|(hold, who)| (*hold, *who)).collect();
                                log.waits.push((me, rounds));
                            }
                            // The one that keeps syncing.
                            1 => {
                                for _ in 0..3 {
                                    hold.sync().expect("it syncs");
                                }
                            }
                            // The one that keeps committing.
                            _ => {
                                for k in 0..3_u8 {
                                    hold.transact(|db| db.put(b"c", &[n, k], &[k; 64]).map(|_| ()))
                                        .expect("it is committed");
                                }
                            }
                        }
                    }
                }) as Part
            })
            .collect();
        let outcome = schedule::run(&machine, seed, Deaths::None, parts);
        assert_eq!(outcome.finding, None, "seed {seed}");
        let log = log.lock().expect("held");
        for (who, rounds) in &log.waits {
            if let Some(again) = synced_again(*who, rounds, &BTreeSet::new()) {
                panic!("seed {seed}: {again}");
            }
            covered += usize::from(rounds.first().is_some_and(|(_, holder)| holder != who));
        }
        assert!(log.syncs.iter().all(|(.., held)| *held), "seed {seed}: synced without the sync lock");
    }
    // That the case is reached: waits of the slow one that another's round answered.
    assert!(covered >= 50, "only {covered} of the slow waiter's waits were answered by another's round");
    eprintln!("group_sync: {covered} of 1,200 slow waits answered by another's round, and none synced again");
}

/// A waiter that must look for its commit between tries of the writer lock, beside a writer that holds the lock in a
/// write it keeps open and syncs from inside it. The writer commits, begins another write and holds it; the waiter,
/// vouching for none of the writer's records, cannot sync without the writer lock and tries it between sleeps; the
/// writer then syncs everything committed from inside its write, and keeps the write open until the waiter is
/// answered. The waiter is answered by the durable number it looks at between tries, with no round of its own, while
/// the lock is still held: one that looked only under the writer lock would wait for the write to end, and here the
/// write ends only once it is answered.
// holds: durable.one-sync-at-a-time
#[test]
fn a_waiter_whose_commit_is_synced_inside_another_s_write_is_answered_while_the_write_is_open() {
    const TURNS: u32 = 20_000;
    for seed in 0..32_u64 {
        let machine = made();
        let log = Shared::default();
        let said: Arc<Mutex<(Option<Seq>, bool, bool)>> = Arc::default();
        let writer: Part = {
            let (log, said) = (Arc::clone(&log), Arc::clone(&said));
            Box::new(move |process: &mut Process| {
                let mut hold = Hold::open(Watched::new(process, &log), WHICH, LEAST).expect("it joins");
                let (seq, ()) = hold.transact(|db| db.put(b"w", b"one", &[1; 64]).map(|_| ())).expect("committed");
                hold.begin().expect("a write is begun");
                said.lock().expect("held").0 = Some(seq);
                // Until the waiter waits, and some turns after, so that it is between tries of the writer lock.
                let mut turns = 0;
                while !said.lock().expect("held").1 || turns < 200 {
                    turns += u32::from(said.lock().expect("held").1);
                    hold.system().now();
                }
                assert!(hold.sync().expect("it syncs") >= seq, "seed {seed}: its own commit is durable");
                let mut turns = 0;
                while !said.lock().expect("held").2 {
                    turns += 1;
                    assert!(
                        turns < TURNS,
                        "seed {seed}: the waiter's commit is durable, and it was not answered while the write was open"
                    );
                    hold.system().now();
                }
                hold.tree().put(b"w", b"two", &[2; 64]).expect("it is put");
                hold.commit().expect("it is committed");
            })
        };
        let waiter: Part = {
            let (log, said) = (Arc::clone(&log), Arc::clone(&said));
            Box::new(move |process: &mut Process| {
                let mut hold = Hold::open(Watched::new(process, &log), WHICH, LEAST).expect("it joins");
                let seq = loop {
                    if let Some(seq) = said.lock().expect("held").0 {
                        break seq;
                    }
                    hold.system().now();
                };
                said.lock().expect("held").1 = true;
                assert!(hold.sync_to(seq).expect("it syncs") >= seq, "seed {seed}");
                said.lock().expect("held").2 = true;
            })
        };
        let outcome = schedule::run(&machine, seed, Deaths::None, vec![writer, waiter]);
        assert_eq!(outcome.finding, None, "seed {seed}");
        let log = log.lock().expect("held");
        assert!(log.syncs.iter().all(|(.., held)| *held), "seed {seed}: synced without the sync lock");
    }
}
