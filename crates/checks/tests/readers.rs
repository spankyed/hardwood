//! Readers in processes of their own, a writer reusing pages under them, and leases running out: every read is
//! of its snapshot or is refused as expired, never of a page that was reused.
//!
//! The writer draws transactions of puts and deletes, now and then a value of several pages, and checkpoints,
//! so that pages are freed and given out again. Readers open snapshots and read them more than once, by key and
//! by range, while commits and the clock go on. The schedule interleaves them at every call, kills processes,
//! and moves the clock by a lease's length. After the run every answer a read gave is held to what the commit it
//! says it is of left, kept by the writer as it committed.

use std::collections::BTreeMap;
use std::ops::Bound;
use std::sync::{Arc, Mutex};

use hardwood_checks::Drawn;
use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Error, Hold};
use hardwood_kernel::journal::LEAST;
use hardwood_sim::machine::{Machine, Process};
use hardwood_sim::schedule::{self, Deaths, Ended, Part};

const WHICH: [u8; 16] = *b"read under reuse";
const PAGE: u32 = 4096;
const TREE: &[u8] = b"t";
/// How many keys: a tree of several leaves, so that a reader comes to pages it has not read before.
const KEYS: u64 = 400;

type Rows = BTreeMap<Vec<u8>, Vec<u8>>;
type Pairs = Vec<(Vec<u8>, Vec<u8>)>;
/// What a run gives: each read with the number its slot held and the commit it was of, what each commit left,
/// and how each process ended.
type Ran = (Vec<(Seq, Seq, Asked)>, BTreeMap<Seq, Rows>, Vec<Ended>);

/// What one read asked and was answered.
enum Asked {
    Get(Vec<u8>, Result<Option<Vec<u8>>, Error>),
    Scan(Vec<u8>, Result<Pairs, Error>),
}

fn key(n: u64) -> Vec<u8> {
    format!("k{n:03}").into_bytes()
}

/// Run one seed: what each read answered, with the commit it was of and the number its slot held, and what each
/// commit left.
fn run(seed: u64) -> Ran {
    let machine = Machine::new();
    let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let mut rows = Rows::new();
    let (first, ()) = maker
        .transact(|db| {
            for n in 0..KEYS {
                db.put(TREE, &key(n), &[b'f'; 60])?;
            }
            Ok(())
        })
        .expect("committed");
    for n in 0..KEYS {
        rows.insert(key(n), vec![b'f'; 60]);
    }
    drop(maker);
    let left = Arc::new(Mutex::new(BTreeMap::from([(first, rows.clone())])));
    let answered = Arc::new(Mutex::new(Vec::new()));
    let mut parts: Vec<Part> = Vec::new();
    let into = Arc::clone(&left);
    parts.push(Box::new(move |process: &mut Process| {
        let mut drawn = Drawn::new(seed ^ 0x5717);
        let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
        // Half the seeds with a lease no reader outlives, so that only the readers' slots keep their pages; half
        // with one every reader does, so that readers are expired.
        hold.set_lease(if seed.is_multiple_of(2) { u64::MAX / 4 } else { 1 });
        for _ in 0..120 {
            // Checkpoints often: until two have passed it, a snapshot is held back by the checkpoint before
            // the newest anyway, and only the readers' slots keep its pages after that.
            if drawn.once_in(2) {
                let _ = hold.checkpoint();
                continue;
            }
            let mut changes: Vec<(Vec<u8>, Option<Vec<u8>>)> = Vec::new();
            for _ in 0..1 + drawn.below(5) {
                let k = key(drawn.below(KEYS));
                if drawn.once_in(4) {
                    changes.push((k, None));
                } else {
                    // Now and then a value of several pages, so that runs of pages are freed and taken.
                    let len = if drawn.once_in(5) { 5000 + drawn.below(9000) } else { 1 + drawn.below(80) };
                    changes.push((k, Some(vec![b'a' + drawn.below(26) as u8; len as usize])));
                }
            }
            let done = hold.transact(|db| {
                for (k, value) in &changes {
                    match value {
                        Some(value) => {
                            db.put(TREE, k, value)?;
                        }
                        None => {
                            db.delete(TREE, k)?;
                        }
                    }
                }
                Ok(())
            });
            let Ok((seq, ())) = done else { return };
            for (k, value) in changes {
                match value {
                    Some(value) => rows.insert(k, value),
                    None => rows.remove(&k),
                };
            }
            into.lock().expect("held").insert(seq, rows.clone());
        }
    }));
    for reader in 0..3_u64 {
        let into = Arc::clone(&answered);
        parts.push(Box::new(move |process: &mut Process| {
            let mut drawn = Drawn::new(seed.wrapping_mul(31) ^ reader);
            let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
            for _ in 0..12 {
                let Ok(mut snapshot) = hold.read() else { continue };
                // Held for many reads, so that commits, checkpoints and the clock pass while it is.
                // Some snapshots for one read, so that many are begun while the writer commits; the rest held long.
                let reads = if drawn.once_in(2) { 1 } else { 10 + drawn.below(40) };
                for _ in 0..reads {
                    let asked = if drawn.once_in(3) {
                        let from = key(drawn.below(KEYS));
                        let range = (Bound::Included(from.clone()), Bound::Unbounded);
                        let read =
                            snapshot.read(|db| db.scan(hardwood_kernel::tree::At::Newest, TREE, &range, false, 8));
                        Asked::Scan(
                            from,
                            read.map(|found| found.into_iter().map(|(k, v)| (k.to_vec(), v.to_vec())).collect()),
                        )
                    } else {
                        let k = key(drawn.below(KEYS));
                        let read = snapshot.read(|db| db.get(hardwood_kernel::tree::At::Newest, TREE, &k));
                        Asked::Get(k, read)
                    };
                    into.lock().expect("held").push((snapshot.held(), snapshot.seq(), asked));
                }
            }
        }));
    }
    let outcome = schedule::run(&machine, seed, Deaths::OneIn { one_in: 400, most: 1 }, parts);
    assert_eq!(outcome.finding, None, "seed {seed}");
    // The longest run of the checks: it stays far under the schedule's bound, so that the bound is not reached by
    // a run that is only slow.
    assert!(outcome.turns <= schedule::TURNS / 4, "seed {seed}: {} turns", outcome.turns);
    let answered = std::mem::take(&mut *answered.lock().expect("held"));
    let left = left.lock().expect("held").clone();
    (answered, left, outcome.ended.into_values().collect())
}

// holds: reader.expired-reads-nothing-reused
#[test]
fn every_read_is_of_its_snapshot_or_refused_and_never_of_a_page_reused() {
    let (mut reads, mut newer, mut expired, mut deaths) = (0, 0, 0, 0);
    // A read of a root newer than its slot holds needs a whole commit made between the slot's swap and the root's
    // load, a turn or two apart: about one seed in twelve reaches one, and seeds 0 to 39 none once a snapshot maps
    // nothing (R4). Two hundred reach it in sixteen.
    for seed in 0..200 {
        let (answered, left, ended) = run(seed);
        deaths += ended.iter().filter(|ended| matches!(ended, Ended::Died(_))).count();
        for (held, seq, asked) in answered {
            assert!(held <= seq, "seed {seed}: a slot holding {held:?} read {seq:?}");
            let Some(rows) = left.get(&seq) else {
                // A commit whose writer died before saying what it left: nothing to hold the read to but that it
                // is of a commit made.
                continue;
            };
            match asked {
                Asked::Get(_, Err(Error::Expired)) | Asked::Scan(_, Err(Error::Expired)) => expired += 1,
                Asked::Get(k, Ok(value)) => {
                    assert_eq!(value.as_ref(), rows.get(&k), "seed {seed}: {k:?} at {seq:?}");
                    reads += 1;
                    newer += usize::from(held != seq);
                }
                Asked::Scan(from, Ok(found)) => {
                    let wanted: Vec<_> = rows.range(from..).take(8).map(|(k, v)| (k.clone(), v.clone())).collect();
                    assert_eq!(found, wanted, "seed {seed}: a scan at {seq:?}");
                    reads += 1;
                    newer += usize::from(held != seq);
                }
                Asked::Get(_, Err(other)) | Asked::Scan(_, Err(other)) => panic!("seed {seed}: {other:?}"),
            }
        }
    }
    assert!(reads > 1000, "{reads} reads");
    assert!(newer > 0 && expired > 0, "{newer} reads of a root newer than the slot held, {expired} expired");
    assert!(deaths > 0, "no process died");
}

/// A snapshot held while another process rewrites every key, again and again, through many checkpoints: its
/// pages are freed many times over, and only its slot keeps them. Read whole afterwards, it is as it was. With a
/// lease that has run out it is refused instead, and never read from pages given out again.
// holds: reader.expired-reads-nothing-reused
#[test]
fn a_snapshot_held_through_every_key_rewritten_is_read_as_it_was_or_refused() {
    use hardwood_kernel::tree::At;
    for expire in [false, true] {
        let machine = Machine::new();
        let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        writer.set_lease(if expire { 1 } else { u64::MAX / 4 });
        let fill = |hold: &mut Hold<Process>, byte: u8| {
            hold.transact(|db| {
                for n in 0..KEYS {
                    db.put(TREE, &key(n), &[byte; 60])?;
                }
                Ok(())
            })
            .expect("committed")
        };
        fill(&mut writer, b'a');
        let mut reading = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
        let mut snapshot = reading.read().expect("a snapshot");
        // One read, so that the snapshot's tree has its root and nothing more in memory.
        let first = snapshot.read(|db| db.get(At::Newest, TREE, &key(0))).expect("read");
        assert_eq!(first, Some(vec![b'a'; 60]));
        for round in 0..12_u8 {
            fill(&mut writer, b'b' + round);
            writer.checkpoint().expect("a checkpoint");
            machine.advance(60_000);
        }
        let all = (Bound::Unbounded, Bound::Unbounded);
        match snapshot.read(|db| db.scan(At::Newest, TREE, &all, false, usize::MAX)) {
            Ok(rows) => {
                assert!(!expire, "a snapshot whose lease ran out while its pages were wanted was read");
                assert_eq!(rows.len(), KEYS as usize);
                assert!(
                    rows.iter().all(|(_, value)| **value == [b'a'; 60]),
                    "the snapshot read bytes of another commit"
                );
            }
            Err(Error::Expired) => assert!(expire, "a snapshot within its lease was refused"),
            Err(other) => panic!("{other:?}"),
        }
    }
}
