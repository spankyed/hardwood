//! Extents leased to processes that fill them outside any lock, as commits are made, checkpoints taken, syncs fail and
//! the session is recovered with the fillers attached, processes die and the power is lost: what is filled and not let
//! go of is as it was filled, whatever is committed meanwhile, and what is committed is as it was committed, whatever is
//! filled.

use std::collections::BTreeMap;
use std::ops::Bound;

use hardwood_checks::Drawn;
use hardwood_kernel::commit::{Error, Hold, Lease};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::System as _;
use hardwood_kernel::tree::{self, At};
use hardwood_sim::Syncing;
use hardwood_sim::machine::{Machine, Name, Process};

const WHICH: [u8; 16] = *b"leased, and kept";
const PAGE: u64 = 4096;
const TREE: &[u8] = b"t";
type Rows = BTreeMap<Vec<u8>, Vec<u8>>;

fn rows_of(hold: &mut Hold<Process>, at: &str) -> Rows {
    if let Err(failed) = hold.catch_up() {
        panic!("{at}: it does not follow: {failed:?}");
    }
    let all = (Bound::Unbounded, Bound::Unbounded);
    match hold.tree().scan(At::Newest, TREE, &all, false, usize::MAX) {
        Err(tree::Error::NoSuchTree) => Rows::new(),
        rows => rows.unwrap_or_else(|failed| panic!("{at}: it is not read: {failed:?}")).into_iter().collect(),
    }
}

/// A lease and what has been filled of it: how many of its pages, from the first.
struct Filled {
    lease: Lease,
    byte: u8,
    pages: u64,
}

struct Live {
    me: u64,
    hold: Hold<Process>,
    leases: Vec<Filled>,
}

#[derive(Default, Debug)]
struct Seen {
    commits: u64,
    checkpoints: u64,
    leases: u64,
    fills: u64,
    ended: u64,
    refused: u64,
    recoveries: u64,
    under_fills: u64,
    died: u64,
    died_with: u64,
    power: u64,
}

struct World {
    machine: Machine,
    at: String,
    live: Vec<Live>,
    rows: Rows,
    /// How many keys have been drawn, by which a process that is expired lets go of what it leased or does not.
    key: u64,
    byte: u8,
}

impl World {
    fn open(&mut self) {
        let process = self.machine.process();
        let me = process.me();
        let hold = Hold::open(process, WHICH, LEAST)
            .unwrap_or_else(|failed| panic!("{}: it does not open: {failed:?}", self.at));
        self.live.push(Live { me, hold, leases: Vec::new() });
    }

    fn let_go(&self) {
        for (lock, of) in self.machine.held_by_the_dead() {
            self.machine.let_go(lock, of);
        }
    }

    /// Every lease of a live process is as it was filled, by what the data file holds, and no two meet.
    fn what_is_filled_is_there(&self) {
        let bytes = self.machine.bytes(Name::Data).expect("there is data");
        let mut extents: Vec<(u64, u64)> = Vec::new();
        for live in &self.live {
            for filled in &live.leases {
                let first = filled.lease.first().get();
                extents.push((first, first + filled.lease.pages()));
                let from = usize::try_from(first * PAGE).expect("it fits");
                let to = from + usize::try_from(filled.pages * PAGE).expect("it fits");
                assert!(
                    bytes.get(from..to).is_some_and(|there| there.iter().all(|byte| *byte == filled.byte)),
                    "{}: what process {} filled from page {first} is written over",
                    self.at,
                    live.me
                );
            }
        }
        extents.sort_unstable();
        assert!(extents.windows(2).all(|two| two[0].1 <= two[1].0), "{}: two leases meet: {extents:?}", self.at);
    }

    /// The sessions' processes are told of a recovery: each recovers, or lets go and comes again with no lease.
    fn attach_again(&mut self, which: usize, seen: &mut Seen) {
        let filled = self.live.iter().any(|live| live.leases.iter().any(|lease| lease.pages > 0));
        match self.live[which].hold.recover() {
            Ok(_) => {
                seen.recoveries += 1;
                seen.under_fills += u64::from(filled);
            }
            Err(Error::Expired) => {
                // It lets go of what it leased, expired as it is, or of none of it, and comes again as another.
                let Live { me, mut hold, leases } = self.live.remove(which);
                for filled in leases {
                    if self.key.is_multiple_of(2) {
                        hold.end_lease(filled.lease).unwrap_or_else(|failed| panic!("{}: {failed:?}", self.at));
                    }
                }
                drop(hold);
                self.machine.kill(me);
                self.let_go();
                self.open();
            }
            Err(failed) => panic!("{}: a recovery failed: {failed:?}", self.at),
        }
    }

    fn commit(&mut self, which: usize, drawn: &mut Drawn, seen: &mut Seen) {
        // Many rows changed, so that many pages are freed and wanted.
        let mut changes: Vec<(Vec<u8>, Option<Vec<u8>>)> = Vec::new();
        for _ in 0..1 + drawn.below(40) {
            self.key += 1;
            let key = format!("k{:03}", drawn.below(160)).into_bytes();
            let len = if drawn.once_in(12) { 5_000 + drawn.below(30_000) } else { 1 + drawn.below(300) };
            changes.push((key, (!drawn.once_in(5)).then(|| vec![b'a' + drawn.below(26) as u8; len as usize])));
        }
        let done = self.live[which].hold.transact(|db| {
            for (key, value) in &changes {
                match value {
                    Some(value) => drop(db.put(TREE, key, value)?),
                    None => drop(db.delete(TREE, key)?),
                }
            }
            Ok(())
        });
        match done {
            Ok(_) => {
                seen.commits += 1;
                for (key, value) in changes {
                    match value {
                        Some(value) => drop(self.rows.insert(key, value)),
                        None => drop(self.rows.remove(&key)),
                    }
                }
            }
            Err(Error::Poisoned | Error::Expired) => self.attach_again(which, seen),
            Err(failed) => panic!("{}: a commit failed: {failed:?}", self.at),
        }
    }
}

fn run(seed: u64, steps: u64, seen: &mut Seen) {
    let mut drawn = Drawn::new(seed);
    let machine = Machine::new();
    machine.draw_from(seed);
    let mut world = World { machine, at: format!("seed {seed}"), live: Vec::new(), rows: Rows::new(), key: 0, byte: 0 };
    let maker = world.machine.process();
    let me = maker.me();
    let hold = Hold::make(maker, 4096, WHICH, LEAST, 1).expect("it is made");
    world.live.push(Live { me, hold, leases: Vec::new() });
    for step in 0..steps {
        world.at = format!("seed {seed}, step {step}");
        if world.live.is_empty() {
            world.open();
        }
        let which = drawn.below(world.live.len() as u64) as usize;
        match drawn.below(40) {
            0..=9 => world.commit(which, &mut drawn, seen),
            10..=13 => match world.live[which].hold.checkpoint() {
                Ok(taken) => seen.checkpoints += u64::from(taken.is_some()),
                Err(Error::Poisoned | Error::Expired) => world.attach_again(which, seen),
                Err(failed) => panic!("{}: a checkpoint failed: {failed:?}", world.at),
            },
            14..=20 => match world.live[which].hold.lease(1 + drawn.below(24)) {
                Ok(lease) => {
                    seen.leases += 1;
                    world.byte = world.byte % 250 + 1;
                    let byte = world.byte;
                    world.live[which].leases.push(Filled { lease, byte, pages: 0 });
                }
                Err(Error::NoLease) => seen.refused += 1,
                Err(Error::Poisoned | Error::Expired) => world.attach_again(which, seen),
                Err(failed) => panic!("{}: a lease failed: {failed:?}", world.at),
            },
            // It fills some more of one, outside any lock, whatever has become of its session.
            21..=28 if !world.live[which].leases.is_empty() => {
                let live = &mut world.live[which];
                let one = drawn.below(live.leases.len() as u64) as usize;
                let filled = &mut live.leases[one];
                let left = filled.lease.pages() - filled.pages;
                if left > 0 {
                    let more = 1 + drawn.below(left);
                    let bytes = vec![filled.byte; usize::try_from(more * PAGE).expect("it fits")];
                    live.hold
                        .fill(&filled.lease, filled.pages, &bytes)
                        .unwrap_or_else(|failed| panic!("{}: a fill failed: {failed:?}", world.at));
                    filled.pages += more;
                    seen.fills += 1;
                }
                if drawn.once_in(4) {
                    live.hold.sync_fills().unwrap_or_else(|failed| panic!("{}: {failed:?}", world.at));
                }
            }
            29..=31 if !world.live[which].leases.is_empty() => {
                let live = &mut world.live[which];
                let one = drawn.below(live.leases.len() as u64) as usize;
                let filled = live.leases.swap_remove(one);
                live.hold.end_lease(filled.lease).unwrap_or_else(|failed| panic!("{}: {failed:?}", world.at));
                seen.ended += 1;
            }
            // A sync fails, as Linux's does, after commits that a recovery has to make again: with the fillers there.
            32..=33 => {
                let synced = world.live[which].hold.sync();
                if let Err(Error::Poisoned | Error::Expired) = synced {
                    world.attach_again(which, seen);
                    continue;
                }
                world.commit(which, &mut drawn, seen);
                let Some(live) = world.live.get_mut(which) else { continue };
                let name = Name::Segment(live.hold.journal().tail().segment);
                if !world.machine.names().contains(&name) {
                    continue;
                }
                // Refused and nothing given up: every commit is there, and a replay of them is what follows.
                world.machine.sync_as(Syncing::Refused);
                world.machine.refuse_next_sync(name);
                match live.hold.sync() {
                    Ok(_) => {}
                    Err(Error::Poisoned | Error::Expired) => world.attach_again(which, seen),
                    Err(failed) => panic!("{}: a sync failed: {failed:?}", world.at),
                }
            }
            34..=35 if world.live.len() < 4 => world.open(),
            // One dies, its leases with it.
            36..=37 => {
                let Live { me, hold, leases } = world.live.remove(which);
                seen.died += 1;
                seen.died_with += u64::from(!leases.is_empty());
                world.machine.kill(me);
                std::mem::forget((hold, leases));
                world.let_go();
            }
            // All of them do, or the power is lost, with everything made durable.
            38 => {
                match world.live[which].hold.sync() {
                    Ok(_) => {}
                    Err(_) => {
                        world.attach_again(which, seen);
                        continue;
                    }
                }
                let power = drawn.once_in(2);
                for Live { me, hold, leases } in std::mem::take(&mut world.live) {
                    if !power {
                        world.machine.kill(me);
                    }
                    std::mem::forget((hold, leases));
                }
                if power {
                    world.machine.restart(drawn.number());
                    seen.power += 1;
                } else {
                    world.let_go();
                }
                world.open();
            }
            _ => {
                let at = world.at.clone();
                match world.live[which].hold.catch_up() {
                    Ok(_) => {
                        let found = rows_of(&mut world.live[which].hold, &at);
                        assert!(found == world.rows, "{at}: {} rows of {}", found.len(), world.rows.len());
                    }
                    Err(Error::Poisoned | Error::Expired) => world.attach_again(which, seen),
                    Err(failed) => panic!("{at}: {failed:?}"),
                }
            }
        }
        world.what_is_filled_is_there();
        // Read through nothing kept in memory: what is committed is what is in the file.
        if let Some(live) = world.live.first_mut()
            && step % 8 == 0
            && live.hold.catch_up().is_ok()
        {
            live.hold.tree().forget();
            let found = rows_of(&mut live.hold, &world.at);
            assert!(found == world.rows, "{}: {} rows of {}", world.at, found.len(), world.rows.len());
        }
    }
}

// holds: reclaim.no-reuse-under-holder
#[test]
fn what_is_filled_under_a_lease_is_kept_and_what_is_committed_is_too() {
    let mut seen = Seen::default();
    for seed in 0..40 {
        run(seed, 300, &mut seen);
    }
    assert!(seen.leases > 500 && seen.fills > 500 && seen.ended > 200 && seen.died_with > 50, "{seen:?}");
    assert!(seen.checkpoints > 300 && seen.recoveries > 100 && seen.under_fills > 60 && seen.power > 30, "{seen:?}");
}
