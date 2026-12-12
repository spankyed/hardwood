//! Several processes on one database, with deaths at any call, losses of power, syncs that fail as Linux's do and
//! what they gave up on let go of, checkpoints damaged so that a recovery has to fall back, and transactions of many
//! records: held against a ledger of every commit made and every number given, and against the reference.
//!
//! A run draws from a seed. Processes commit (a few puts, or four values that make the commit several records),
//! sync, checkpoint, read, close and open, each call of the system counted and one process in a while killed at one
//! of them; every process is killed at once; and the power is lost. After each, what there is must be what the
//! contract lets it be, whatever the kernel's own numbers say:
//!
//! - the rows are those of a commit the ledger has, none older than one answered durable (`commit.durable-prefix`
//!   holds the same, of fewer kinds of crash), a commit of several records whole or not at all, whatever process
//!   died in it (`commit.unfinished-never-replayed`), and those a recovery from the checkpoint it took and the
//!   journal after it, or from the one before where the newest was damaged, gives (`replay.equals-live`);
//! - a number once answered Durable is durable for ever: it is of every state that comes after, through any loss of
//!   power, and through any failed sync (`commit.durable-after-sync`, `sync.failed-is-not-believed`);
//! - a number answered Lost is of none, and no number held is answered the other way
//!   (`durable.answered-by-its-epoch`);
//! - no number is given twice (`sequence.never-reissued`).

use crate::watched;

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use hardwood_checks::Drawn;
use hardwood_checks::walk::{Said, accounted, chain_pages, pages_under, walk};
use hardwood_format::journal::Kind;
use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Durability, Error, Hold, Reader};
use hardwood_kernel::journal::{self, Journal, LEAST};
use hardwood_kernel::system::{File as _, System as _};
use hardwood_kernel::tree::{At, Db};
use hardwood_sim::Syncing;
use hardwood_sim::machine::{Machine, Name, Process};
use watched::{Call, Watched, Watcher};

const WHICH: [u8; 16] = *b"a session's own!";
const PAGE: u32 = 4096;
type Rows = BTreeMap<Vec<u8>, Vec<u8>>;

/// The calls a process has made of its system, and the one it dies at: that call and every one after it do nothing.
struct Life {
    machine: Machine,
    me: u64,
    made: Cell<u64>,
    dies_at: Cell<u64>,
}

impl Watcher for Life {
    fn before(&self, _: Call) {
        let made = self.made.replace(self.made.get() + 1);
        if made == self.dies_at.get() {
            self.machine.kill(self.me);
        }
    }
}

type Mortal = Watched<Process>;

/// How many of each thing a run did, that it reached what it is for.
#[derive(Default, Debug)]
struct Seen {
    commits: u64,
    large: u64,
    syncs: u64,
    failed_syncs: u64,
    write_backs: u64,
    data_write_backs: u64,
    snapshots: u64,
    snapshots_read: u64,
    snapshots_expired: u64,
    recoveries: u64,
    refused_recoveries: u64,
    unknown: u64,
    checkpoints: u64,
    damaged: u64,
    died_in: u64,
    opens: u64,
    power: u64,
    went_back: u64,
    durable: u64,
    lost: u64,
    unknown_kept: u64,
    unknown_gone: u64,
}

/// A process, its hold, and whether it is the one that has to attach again.
struct Live {
    life: Rc<Life>,
    hold: Hold<Mortal>,
    /// The snapshots it holds: each, the rows it is to have, and the generation it was begun in.
    snapshots: Vec<(Reader<Mortal>, Rows, u64)>,
}

/// What a run has made and been told: the ledger.
struct World {
    machine: Machine,
    at: String,
    live: Vec<Live>,
    /// The rows each commit left, by its place in the history, the first the empty database.
    states: Vec<Rows>,
    /// The number of each commit of the history, its place in it. A commit of the kernel's own is not here.
    history: BTreeMap<Seq, usize>,
    /// Every number a commit was answered with.
    issued: BTreeSet<Seq>,
    /// Every number answered Durable, of those the rows of the latest state are to hold for ever.
    durable: BTreeSet<Seq>,
    key: u32,
    /// Whether what the newest state is is not known until a process says.
    unsure: bool,
    /// Whether the system has given up on some of the journal, and nothing has been made durable since: a commit can
    /// be gone then with no power lost.
    gave_up: bool,
    /// How many calls the last commit made that lived: one of few records, and one of many.
    calls: [u64; 2],
}

fn rows_of(hold: &mut Hold<Mortal>, at: &str) -> Rows {
    // A process that joins has the tree as its file has it, and follows the newest commit before it is read.
    if let Err(failed) = hold.catch_up() {
        panic!("{at}: it does not follow the newest commit: {failed:?}");
    }
    let all = (Bound::Unbounded, Bound::Unbounded);
    match hold.tree().scan(At::Newest, b"t", &all, false, usize::MAX) {
        Err(hardwood_kernel::tree::Error::NoSuchTree) => Rows::new(),
        rows => rows.unwrap_or_else(|failed| panic!("{at}: it is not read: {failed:?}")).into_iter().collect(),
    }
}

impl World {
    fn new(seed: u64) -> World {
        let machine = Machine::new();
        machine.draw_from(seed);
        World {
            machine,
            at: String::new(),
            live: Vec::new(),
            states: vec![Rows::new()],
            history: BTreeMap::new(),
            issued: BTreeSet::new(),
            durable: BTreeSet::new(),
            key: 0,
            unsure: false,
            gave_up: false,
            calls: [50, 120],
        }
    }

    fn process(&mut self) -> (Mortal, Rc<Life>) {
        let process = self.machine.process();
        let me = process.me();
        let life =
            Rc::new(Life { machine: self.machine.clone(), me, made: Cell::new(0), dies_at: Cell::new(u64::MAX) });
        (Watched { inner: process, by: Rc::clone(&life) as Rc<dyn Watcher> }, life)
    }

    /// The processes that are dead are let go of, with what they held.
    fn bury(&mut self) {
        for (lock, process) in self.machine.held_by_the_dead() {
            self.machine.let_go(lock, process);
        }
        let machine = self.machine.clone();
        let (alive, dead): (Vec<Live>, Vec<Live>) =
            std::mem::take(&mut self.live).into_iter().partition(|live| machine.is_alive(live.life.me));
        self.live = alive;
        // A dead process lets go of nothing: what is left of it is dropped, and does nothing.
        dead.iter().for_each(|live| self.machine.bury(live.life.me));
        drop(dead);
    }

    /// A process closes: it lets go of what it held, and is there no longer.
    fn close(&mut self, which: usize) {
        let Live { life, hold, snapshots } = self.live.remove(which);
        drop((snapshots, hold));
        self.machine.kill(life.me);
        self.bury();
    }

    /// Put the live state the run believes in: where in the history the newest commit is, and no more of the history.
    fn settle(&mut self, found: &Rows, seen: &mut Seen) {
        let newest = self.states.len() - 1;
        let place = self.states.iter().rposition(|rows| rows == found);
        let Some(place) = place else { panic!("{}: it holds {} rows no commit left", self.at, found.len()) };
        // Nothing answered Durable is of a commit the state does not have.
        for seq in &self.durable {
            assert!(
                self.history.get(seq).is_some_and(|of| *of <= place),
                "{}: it opened to commit {place} of {newest}, and {seq:?} was answered Durable",
                self.at
            );
        }
        if place < newest {
            seen.went_back += 1;
        }
        self.states.truncate(place + 1);
        self.history.retain(|_, of| *of <= place);
        self.unsure = false;
    }

    /// Commit puts by a live process, if it lives to say: the rows after, and what the commit's number is.
    fn commit(&mut self, which: usize, large: bool, dies_at: u64, seen: &mut Seen) {
        self.key += 1;
        let key = self.key;
        let before = self.states.last().expect("a state").clone();
        let mut after = before.clone();
        let values: Vec<(Vec<u8>, Vec<u8>)> = if large {
            (0..4u8)
                .map(|part| {
                    let mut value = vec![part; 300 << 10];
                    value[..4].copy_from_slice(&key.to_le_bytes());
                    (format!("large/{part}").into_bytes(), value)
                })
                .collect()
        } else {
            vec![(format!("k{key:05}").into_bytes(), key.to_le_bytes().to_vec())]
        };
        for (key, value) in &values {
            after.insert(key.clone(), value.clone());
        }
        let live = &mut self.live[which];
        let began = live.life.made.get();
        live.life.dies_at.set(began.saturating_add(dies_at));
        let answered = catch_unwind(AssertUnwindSafe(|| {
            live.hold.transact(|db| {
                for (key, value) in &values {
                    db.put(b"t", key, value)?;
                }
                Ok(())
            })
        }));
        live.life.dies_at.set(u64::MAX);
        let calls = live.life.made.get() - began;
        let alive = self.machine.is_alive(live.life.me);
        if !alive {
            seen.died_in += 1;
        }
        match answered {
            Ok(Ok((seq, ()))) if alive => {
                assert!(self.issued.insert(seq), "{}: {seq:?} is given twice", self.at);
                seen.commits += 1;
                self.calls[usize::from(large)] = calls;
                seen.large += u64::from(large);
                self.states.push(after);
                let place = self.states.len() - 1;
                self.history.insert(seq, place);
            }
            Ok(Err(Error::Poisoned | Error::Expired | Error::Journal(journal::Error::Unreadable { .. }))) if alive => {
                self.attach_again(which, seen)
            }
            // The append was refused, a sync it needs among what was: made or not, which the recovery finds.
            Ok(Err(Error::Unknown)) if alive => {
                assert!(
                    self.live[which].hold.lock_file().generation().poisoned,
                    "{}: what is not known is not left to be recovered",
                    self.at
                );
                seen.unknown += 1;
                self.states.push(after);
                self.unsure = true;
                self.attach_again(which, seen);
            }
            Ok(Err(failed)) if alive => panic!("{}: a commit failed: {failed:?}", self.at),
            // It died in it, or was dead: made or not, which another finds.
            _ => {
                self.bury();
                self.found_after_a_death(&before, after, seen);
            }
        }
    }

    /// What the commit that died left: made whole, or not at all. A process that lives says which, or one opened does.
    fn found_after_a_death(&mut self, before: &Rows, after: Rows, seen: &mut Seen) {
        self.states.push(after.clone());
        self.unsure = true;
        if self.live.is_empty() {
            self.open(seen);
        } else {
            match self.live[0].hold.catch_up() {
                Ok(_) => {
                    let found = rows_of(&mut self.live[0].hold, &self.at);
                    self.settle(&found, seen);
                }
                Err(Error::Poisoned | Error::Expired | Error::Journal(journal::Error::Unreadable { .. })) => {
                    self.attach_again(0, seen)
                }
                Err(failed) => panic!("{}: a process after a death: {failed:?}", self.at),
            }
        }
        let found = self.states.last().expect("a state");
        // No power was lost and no sync failed: what was committed before is there.
        if self.gave_up {
            return;
        }
        assert!(*found == after || found == before, "{}: part of a transaction, or a commit before it gone", self.at);
        if *found == after {
            seen.unknown_kept += 1;
        } else {
            seen.unknown_gone += 1;
        }
    }

    /// Open the database by a new process: what it opens to is settled.
    fn open(&mut self, seen: &mut Seen) {
        seen.opens += 1;
        let (mortal, life) = self.process();
        let hold = Hold::open(mortal, WHICH, LEAST)
            .unwrap_or_else(|failed| panic!("{}: it does not open: {failed:?}", self.at));
        self.live.push(Live { life, hold, snapshots: Vec::new() });
        let which = self.live.len() - 1;
        let found = rows_of(&mut self.live[which].hold, &self.at);
        if self.live.len() > 1 && !self.unsure {
            assert!(
                Some(&found) == self.states.last(),
                "{}: it joined to {} rows, of {}",
                self.at,
                found.len(),
                self.states.last().expect("a state").len()
            );
        }
        self.settle(&found, seen);
        let committed = self.live[which].hold.lock_file().committed();
        self.ask_durable(which, committed, seen);
    }

    /// Attach again a process whose session was recovered or is poisoned.
    fn attach_again(&mut self, which: usize, seen: &mut Seen) {
        let mut recovered = self.live[which].hold.recover();
        // Each sync refused of a file this session had not synced since is refused in the recovery, which leaves the
        // flag set: the next finishes it.
        for _ in 0..8 {
            if matches!(recovered, Err(Error::Poisoned)) {
                seen.refused_recoveries += 1;
                recovered = self.live[which].hold.recover();
            }
        }
        match recovered {
            Ok(_) => {
                seen.recoveries += 1;
                let found = rows_of(&mut self.live[which].hold, &self.at);
                self.settle(&found, seen);
                let committed = self.live[which].hold.lock_file().committed();
                self.ask_durable(which, committed, seen);
            }
            Err(Error::Expired) => {
                // Another recovered it: it lets go, and a process of its own joins.
                self.close(which);
                self.open(seen);
            }
            Err(failed) => panic!("{}: a recovery failed: {failed:?}", self.at),
        }
    }

    /// Ask a process of every number given whether it is durable, and hold what it says to the ledger.
    fn ask_durable(&mut self, which: usize, committed: Seq, seen: &mut Seen) {
        let _ = committed;
        // The newest, and some of every epoch before: each asked is a scan of the epochs.
        let newest = self.issued.len().saturating_sub(24);
        let every = (newest / 24).max(1);
        let asked: Vec<Seq> = self
            .issued
            .iter()
            .enumerate()
            .filter(|(at, _)| *at >= newest || at % every == 0)
            .map(|(_, seq)| *seq)
            .collect();
        for seq in asked {
            match self.live[which].hold.durable(seq) {
                Ok(Durability::Durable) => {
                    seen.durable += 1;
                    assert!(
                        self.history.contains_key(&seq),
                        "{}: {seq:?} is not of the history, and it is answered Durable",
                        self.at
                    );
                    self.durable.insert(seq);
                }
                Ok(Durability::Lost) => {
                    seen.lost += 1;
                    assert!(
                        !self.history.contains_key(&seq),
                        "{}: {seq:?} is of the history, and it is answered Lost",
                        self.at
                    );
                    assert!(!self.durable.contains(&seq), "{}: {seq:?} was Durable, and is Lost", self.at);
                }
                Ok(Durability::NotYet) => {
                    assert!(
                        self.history.contains_key(&seq) || !self.durable.contains(&seq),
                        "{}: {seq:?} was Durable, and is not yet",
                        self.at
                    );
                }
                Err(Error::Poisoned | Error::Expired | Error::Journal(journal::Error::Unreadable { .. })) => return,
                Err(failed) => panic!("{}: durable({seq:?}): {failed:?}", self.at),
            }
        }
    }
}

/// The checkpoints the session stands on, which a recovery may start from, are each a tree that verifies, whatever has
/// been written since, but for one that was damaged.
fn kept_checkpoints_verify(world: &World, damaged: Option<Seq>) {
    let Some(live) = world.live.first() else { return };
    let (newest, previous) = live.hold.lock_file().checkpoints();
    let mut process = world.machine.process();
    let mut journal = Journal::open(&mut process, WHICH, LEAST).expect("it is found");
    let (mut checkpoints, mut commits) = (Vec::<(Seq, _, _)>::new(), BTreeSet::new());
    let mut reading = journal.read();
    while let Some((_, record)) = reading.next(&mut process).expect("it is read") {
        match record.kind {
            Kind::Commit { seq, .. } => drop(commits.insert(seq)),
            Kind::Checkpoint { seq, root, space, .. } if commits.contains(&seq) => {
                // Taken again of one commit, the last is the one that counts.
                checkpoints.retain(|(other, ..)| *other != seq);
                checkpoints.push((seq, root, space));
            }
            _ => {}
        }
    }
    checkpoints.sort_by_key(|(seq, ..)| *seq);
    for (at, (seq, root, space)) in checkpoints.iter().enumerate() {
        if ![newest, previous].contains(seq) || damaged == Some(*seq) {
            continue;
        }
        let since = if at == 0 { Seq::NONE } else { checkpoints[at - 1].0 };
        let mut tree = Db::open(process.data().expect("there is data")).expect("it opens");
        let follows = tree.follow(*seq, *root, *space);
        let verifies = tree.verify(since);
        assert!(
            follows.is_ok() && verifies.is_ok(),
            "{}: the checkpoint of {seq:?}, of {} kept, is not whole: {follows:?}, {verifies:?}",
            world.at,
            checkpoints.len()
        );
    }
    let me = process.me();
    world.machine.kill(me);
}

/// Every page before the end that has been given out is the newest commit's, or free, or waits to be, and is one of
/// those alone, as the process that follows that commit has it. A page that is none of them is nobody's, and is never
/// given out again.
fn every_page_is_somebodys(world: &mut World, which: usize) {
    let at = world.at.clone();
    if world.live[which].hold.catch_up().is_err() {
        return;
    }
    let file = world.machine.bytes(Name::Data).expect("there is data");
    let hold = &mut world.live[which].hold;
    let lock = hold.lock_file();
    let words = lock.words(lock.state().in_use);
    let newest = walk(&file, words.catalog).unwrap_or_else(|failed| panic!("{at}: {failed}"));
    let db = hold.tree();
    let end = db.store().end();
    let free: Vec<(u64, u64)> = db.space().free().collect();
    let space = words
        .space
        .map(|spill| chain_pages(&file, spill, u64::from(PAGE)).unwrap_or_else(|failed| panic!("{at}: {failed}")));
    let space = space.unwrap_or_default();
    let mut said = Said { end, free, waiting: BTreeSet::new(), space };
    for (_, (first, pages)) in db.space().queued() {
        said.waiting.extend(first..first + pages);
    }
    for (_, child, level) in db.dropped().collect::<Vec<_>>() {
        said.waiting.extend(pages_under(&file, &child, level).unwrap_or_else(|failed| panic!("{at}: {failed}")));
    }
    accounted(&newest, &[], &said).unwrap_or_else(|failed| panic!("{at}: {failed}"));
}

/// Damage the newest checkpoint's root page, if it and one before it are recorded: what its sync left is not to be
/// trusted, and the recovery is to take the one before.
fn damage(world: &mut World, root: Option<u64>) -> bool {
    let Some(page) = root else { return false };
    let mut process = world.machine.process();
    let mut data = process.data().expect("there is data");
    data.write(page * u64::from(PAGE) + 64, &[0x5A; 32]).expect("it is written");
    // Each refusal asked for and not come to yet comes to one of these syncs, which leaves what it was given to the next.
    let synced = (0..16).any(|_| data.sync().is_ok());
    assert!(synced, "it is synced");
    true
}

fn run(seed: u64, steps: usize, seen: &mut Seen) {
    let mut drawn = Drawn::new(seed);
    let mut world = World::new(seed);
    world.at = format!("seed {seed}");
    // The first process makes the database.
    let (mortal, life) = world.process();
    let hold = Hold::make(mortal, PAGE, WHICH, LEAST, 1).expect("it is made");
    world.live.push(Live { life, hold, snapshots: Vec::new() });
    // The root of the newest checkpoint, and whether one is before it.
    let mut newest_root: Option<u64> = None;
    let mut newest_seq: Option<Seq> = None;
    // The checkpoints taken since one was damaged: the contract covers one that does not verify, so two whole ones
    // are taken before another is damaged.
    let mut whole = 2;
    let mut damaged_at = None;
    for step in 0..steps {
        world.at = format!("seed {seed}, step {step}");
        world.bury();
        if world.live.is_empty() {
            world.open(seen);
            newest_root = None;
        }
        let which = drawn.below(world.live.len() as u64) as usize;
        match drawn.below(48) {
            0..=15 => {
                let large = drawn.once_in(10);
                let dies_at =
                    if drawn.once_in(6) { drawn.below(world.calls[usize::from(large)] + 2) } else { u64::MAX };
                world.commit(which, large, dies_at, seen);
            }
            16..=20 => {
                let made = world.live[which].hold.sync();
                match made {
                    Ok(_) => {
                        seen.syncs += 1;
                        world.gave_up = false;
                    }
                    Err(Error::Poisoned | Error::Expired | Error::Journal(journal::Error::Unreadable { .. })) => {
                        world.attach_again(which, seen)
                    }
                    Err(failed) => panic!("{}: a sync failed: {failed:?}", world.at),
                }
                let committed = world.live[which].hold.lock_file().committed();
                world.ask_durable(which, committed, seen);
            }
            // The system fails to write back what it was given of the journal, and tells those that have it open when
            // they next sync it, if they live to.
            39 if drawn.once_in(2) => {
                let name = Name::Segment(world.live[which].hold.journal().tail().segment);
                if world.machine.names().contains(&name) {
                    world.machine.write_back_fails(name);
                    world.gave_up = true;
                    seen.write_backs += 1;
                    if drawn.once_in(2) {
                        world.machine.evict(name);
                    }
                }
            }
            // Or of the data file, which is let go of only once nobody is there to read it.
            38 if drawn.once_in(2) => {
                world.machine.write_back_fails(Name::Data);
                seen.data_write_backs += 1;
            }
            // A sync that fails as Linux's does: some of what is dirty is written, the rest is given up on.
            21..=23 => {
                let name = if drawn.once_in(3) {
                    Name::Data
                } else {
                    Name::Segment(world.live[which].hold.journal().tail().segment)
                };
                if !world.machine.names().contains(&name) {
                    continue;
                }
                world.machine.sync_as(Syncing::AsLinux);
                world.machine.refuse_next_sync(name);
                let made = world.live[which].hold.sync();
                world.machine.sync_as(Syncing::Refused);
                if made.is_err() {
                    seen.failed_syncs += 1;
                    world.gave_up = true;
                    // What it gave up on is let go of by the system before or after the recovery. With the session not
                    // to be recovered, the process was one that another recovery expired, and what was given up on of
                    // the data file is read by the rest as it was: the limit the design says is left.
                    if drawn.once_in(2) && world.live[which].hold.lock_file().generation().poisoned {
                        world.machine.evict(name);
                    }
                    world.attach_again(which, seen);
                }
            }
            24..=26 => {
                let taken = world.live[which].hold.checkpoint();
                match taken {
                    Ok(Some(seq)) => {
                        seen.checkpoints += 1;
                        newest_seq = Some(seq);
                        // Taken again of the commit whose checkpoint was damaged, it is laid out again.
                        damaged_at = damaged_at.filter(|damaged| *damaged != seq);
                        whole += 1;
                        let lock = world.live[which].hold.lock_file();
                        let checkpoints = lock.checkpoints();
                        newest_root =
                            (checkpoints.1 != Seq::NONE).then(|| lock.root().map(|(page, _)| page.get())).flatten();
                    }
                    Ok(None) => {}
                    Err(Error::Poisoned | Error::Expired | Error::Journal(journal::Error::Unreadable { .. })) => {
                        world.attach_again(which, seen)
                    }
                    // Its record may be whole: either way the session is to be recovered.
                    Err(Error::Unknown) => world.attach_again(which, seen),
                    Err(failed) => panic!("{}: a checkpoint failed: {failed:?}", world.at),
                }
            }
            // A process joins or another is closed.
            27..=29 if world.live.len() < 4 => world.open(seen),
            30 => {
                if world.live.len() > 1 {
                    world.close(which);
                }
            }
            // A process dies where it stands, and is let go of.
            31..=32 => {
                world.machine.kill(world.live[which].life.me);
                world.bury();
                seen.died_in += 1;
            }
            // Every process dies, or the power is lost, and one opens.
            33..=36 => {
                let power = drawn.once_in(2);
                let damaged = drawn.once_in(3) && newest_root.is_some() && whole >= 2;
                let dead = std::mem::take(&mut world.live);
                if power {
                    world.machine.restart(drawn.number());
                    seen.power += 1;
                } else {
                    dead.iter().for_each(|live| world.machine.kill(live.life.me));
                    for (lock, process) in world.machine.held_by_the_dead() {
                        world.machine.let_go(lock, process);
                    }
                    seen.died_in += 1;
                }
                dead.iter().for_each(|live| world.machine.bury(live.life.me));
                drop(dead);
                if damaged && damage(&mut world, newest_root) {
                    seen.damaged += 1;
                    whole = 0;
                    damaged_at = newest_seq;
                }
                newest_root = None;
                world.machine.evict(Name::Data);
                world.open(seen);
            }
            // A snapshot is begun, of what was committed last, and held: what it holds back, a replay of the same
            // commits does not, and lays out what it writes elsewhere.
            40..=42 if world.live[which].snapshots.len() < 4 => {
                let generation = world.live[which].hold.lock_file().generation().number;
                match world.live[which].hold.read() {
                    Ok(snapshot) => {
                        let rows = world.states.last().expect("a state").clone();
                        world.live[which].snapshots.push((snapshot, rows, generation));
                        seen.snapshots += 1;
                    }
                    Err(Error::Poisoned | Error::Expired) => world.attach_again(which, seen),
                    Err(failed) => panic!("{}: a snapshot is not begun: {failed:?}", world.at),
                }
            }
            // One is read: as it was, or refused if its session has been recovered since, or is to be.
            43..=47 if !world.live[which].snapshots.is_empty() => {
                let live = &mut world.live[which];
                let one = drawn.below(live.snapshots.len() as u64) as usize;
                let (mut snapshot, rows, begun) = live.snapshots.swap_remove(one);
                let generation = live.hold.lock_file().generation();
                let all = (Bound::Unbounded, Bound::Unbounded);
                let found = snapshot.read(|db| match db.scan(At::Newest, b"t", &all, false, usize::MAX) {
                    Err(hardwood_kernel::tree::Error::NoSuchTree) => Ok(Vec::new()),
                    found => found,
                });
                if generation.poisoned || generation.number != begun {
                    assert!(
                        matches!(found, Err(Error::Expired)),
                        "{}: a snapshot of a session since recovered is given",
                        world.at
                    );
                    seen.snapshots_expired += 1;
                } else {
                    let found = found.unwrap_or_else(|failed| panic!("{}: a snapshot: {failed:?}", world.at));
                    let found: Rows = found.into_iter().collect();
                    assert!(found == rows, "{}: a snapshot is not as it was", world.at);
                    seen.snapshots_read += 1;
                }
            }
            // Who is alive and current reads what is there.
            _ => match world.live[which].hold.catch_up() {
                Ok(committed) => {
                    let found = rows_of(&mut world.live[which].hold, &world.at);
                    assert!(
                        Some(&found) == world.states.last(),
                        "{}: what it holds is not what was last committed",
                        world.at
                    );
                    world.ask_durable(which, committed, seen);
                }
                Err(Error::Poisoned | Error::Expired | Error::Journal(journal::Error::Unreadable { .. })) => {
                    world.attach_again(which, seen)
                }
                Err(failed) => panic!("{}: it does not catch up: {failed:?}", world.at),
            },
        }
        world.bury();
        kept_checkpoints_verify(&world, damaged_at);
        if !world.live.is_empty() {
            every_page_is_somebodys(&mut world, 0);
        }
    }
}

// holds: commit.durable-after-sync
// holds: commit.unfinished-never-replayed
// holds: sequence.never-reissued
// holds: durable.answered-by-its-epoch
// holds: sync.failed-is-not-believed
// holds: replay.equals-live
// holds: space.every-page-accounted
#[test]
fn what_is_durable_stays_and_what_is_lost_is_lost_through_deaths_power_and_failed_syncs() {
    let mut seen = Seen::default();
    for seed in 0..6 {
        run(seed, 200, &mut seen);
    }
    assert!(
        seen.commits > 250
            && seen.large > 25
            && seen.syncs > 60
            && seen.failed_syncs > 20
            && seen.write_backs > 8
            && seen.data_write_backs > 4
            && seen.recoveries > 30,
        "{seen:?}"
    );
    assert!(
        seen.checkpoints > 25 && seen.damaged > 3 && seen.died_in > 80 && seen.power > 30 && seen.opens > 150,
        "{seen:?}"
    );
    assert!(seen.went_back > 40 && seen.durable > 5_000 && seen.lost > 1_000, "{seen:?}");
    assert!(
        seen.snapshots_read > 6 && seen.snapshots_expired > 2 && seen.unknown_kept > 2 && seen.unknown_gone > 15,
        "{seen:?}"
    );
}

#[test]
#[ignore = "minutes: sixty seeds of three hundred steps each"]
fn what_is_durable_stays_over_sixty_longer_seeds() {
    let threads: Vec<_> = (0..6)
        .map(|nth| {
            std::thread::spawn(move || {
                let mut seen = Seen::default();
                for seed in (100 + nth..160).step_by(6) {
                    run(seed, 360, &mut seen);
                }
                seen
            })
        })
        .collect();
    for thread in threads {
        let seen = thread.join().unwrap_or_else(|panicked| std::panic::resume_unwind(panicked));
        assert!(
            seen.commits > 750 && seen.damaged > 8 && seen.unknown_kept > 12 && seen.snapshots_read > 30,
            "{seen:?}"
        );
    }
}

/// A process dies at each call of a transaction of several records, and another goes on: one that was there, or one
/// that recovers what nobody has open. Where the transaction was not made, the tail is where it was before, so that
/// what it wrote is written over and never stepped past; and the commit after, as large, is read whole by the next
/// recovery.
// holds: commit.unfinished-never-replayed
#[test]
fn what_a_transaction_that_died_wrote_is_written_over_whoever_goes_on() {
    let (mut gone, mut made, mut wrote) = (0, 0, 0);
    for recovers in [false, true] {
        for call in 0.. {
            let at = format!("recovers {recovers}, call {call}");
            let mut world = World::new(0);
            let (mortal, life) = world.process();
            let mut dies = Hold::make(mortal, PAGE, WHICH, LEAST, 1).expect("it is made");
            dies.transact(|db| db.put(b"t", b"k", b"first")).expect("it is committed");
            dies.sync().expect("it is synced");
            let tail = dies.journal().tail();
            let before = rows_of(&mut dies, &at);
            let mut other = None;
            if !recovers {
                let (mortal, _) = world.process();
                other = Some(Hold::open(mortal, WHICH, LEAST).expect("it joins"));
            }
            let large = |hold: &mut Hold<Mortal>, byte: u8| {
                hold.transact(|db| {
                    for part in 0..4_u8 {
                        db.put(b"t", &[part], &vec![byte; 300 << 10])?;
                    }
                    Ok(())
                })
            };
            life.dies_at.set(life.made.get() + call);
            let answered = catch_unwind(AssertUnwindSafe(|| large(&mut dies, 7)));
            if world.machine.is_alive(life.me) {
                assert!(matches!(answered, Ok(Ok(_))), "{at}");
                break;
            }
            drop(dies);
            for (lock, process) in world.machine.held_by_the_dead() {
                world.machine.let_go(lock, process);
            }
            let written = world.machine.bytes(Name::Segment(0)).expect("it is there");
            let wrote_some = written[tail.at as usize..][..4] != [0; 4];
            let mut other = other.unwrap_or_else(|| {
                let (mortal, _) = world.process();
                Hold::open(mortal, WHICH, LEAST).expect("it opens")
            });
            let found = rows_of(&mut other, &at);
            if found == before {
                assert_eq!(other.journal().tail(), tail, "{at}: what the dead wrote is stepped past");
                gone += 1;
                wrote += usize::from(wrote_some);
            } else {
                assert_eq!(found.len(), 5, "{at}: part of a transaction");
                made += 1;
            }
            // What it found is so for good: the journal's last commit, read afresh, is the one it goes on from.
            let mut again = world.machine.process();
            let mut journal = Journal::open(&mut again, WHICH, LEAST).expect("it is found");
            let mut reading = journal.read();
            let mut last = None;
            while let Some((_, record)) = reading.next(&mut again).expect("it is read") {
                if let Kind::Commit { seq, .. } = record.kind {
                    last = Some(seq);
                }
            }
            assert_eq!(last, Some(other.lock_file().committed()), "{at}: the journal's last commit is another");
            // As large again, so that what is written over is not all of what the dead wrote, and then another
            // recovery reads it all.
            large(&mut other, 8).expect("it is committed");
            let wanted = rows_of(&mut other, &at);
            let me = other.system().me();
            drop(other);
            world.machine.kill(me);
            for (lock, process) in world.machine.held_by_the_dead() {
                world.machine.let_go(lock, process);
            }
            let (mortal, _) = world.process();
            let mut after = Hold::open(mortal, WHICH, LEAST).expect("it opens");
            assert!(rows_of(&mut after, &at) == wanted, "{at}: a recovery after it gives other rows");
        }
    }
    // A commit's values go out in the calls of its runs since W3c, and the transaction asks fewer: 118 gone and 48
    // having written some before, 110 and 40 after. A release build asks fewer again, with no length asked at each
    // take of the writer lock (W11) or before a read (W12), so fewer of the calls a process dies at are after it
    // wrote: 122 gone, 44 having written some and 70 made in a build with checks, and 106, 32 and 70 in release.
    let wrote_least = if cfg!(debug_assertions) { 32 } else { 24 };
    assert!(gone > 100 && wrote > wrote_least && made > 10, "{gone} gone, {wrote} having written some, {made} made");
}
