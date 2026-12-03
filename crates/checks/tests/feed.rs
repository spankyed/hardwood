//! The journal as a feed, held to what was committed: a writer process commits, small and larger than a journal
//! record, and checkpoints, which trim the journal; two consumer processes read the commits after their cursors
//! (`Hold::changes`), and in one commit record what they processed and put their cursors at the last
//! (`Db::advance`), or die before that commit, or, told the journal no longer holds every commit after the cursor,
//! rebuild in a write and put the cursor at the commit that write reads from.
//!
//! Held against a ledger of every commit made, by whom, and with what keys (`feed.passes-nothing`):
//!
//! - a read after a cursor is given every commit after it, in order, none missing and none made up, each with
//!   ranges that meet every key it put (a commit larger than a record included, whatever segments it lies across),
//!   or is told the journal no longer holds them;
//! - no consumer processes a commit twice;
//! - no consumer's cursor passes a commit it neither processed nor rebuilt past;
//! - and where the cap is wide, no consumer is ever told the journal no longer holds what it needs: the trim kept
//!   it for the cursors.

use std::collections::BTreeSet;

use hardwood_checks::Drawn;
use hardwood_format::seq::Seq;
use hardwood_kernel::commit::Hold;
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::System;
use hardwood_kernel::tracked::Ranges;
use hardwood_kernel::tree::At;
use hardwood_sim::machine::{Machine, Process};

const WHICH: [u8; 16] = *b"the feed's own d";

/// A consumer: its name, its hold, its cursor, what it processed and how far it rebuilt.
struct Consumer {
    name: Vec<u8>,
    hold: Hold<Process>,
    cursor: Seq,
    processed: BTreeSet<Seq>,
    rebuilt_past: Seq,
}

/// How many times each was seen, that the run had something to hold.
#[derive(Default, Debug)]
struct Seen {
    given: u64,
    behind: u64,
    rebuilt: u64,
    died: u64,
    large: u64,
    trimmed: u64,
    aimed: u64,
}

fn run(seed: u64, steps: u64, cap: u64, seen: &mut Seen) {
    let machine = Machine::new();
    let mut drawn = Drawn::new(seed);
    let mut writer = Hold::make(machine.process(), 4096, WHICH, LEAST, 1).expect("it is made");
    writer.set_feed_cap(cap);
    // Every commit made, from here, and the keys each put into `t`.
    let mut made: Vec<(Seq, Vec<Vec<u8>>)> = Vec::new();
    let start = writer.lock_file().committed();
    let mut consumers: Vec<Consumer> = (0..2u8)
        .map(|n| {
            let hold = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
            Consumer { name: vec![b'c', n], hold, cursor: start, processed: BTreeSet::new(), rebuilt_past: start }
        })
        .collect();
    // Each consumer registered at the start, in a commit of its own.
    for consumer in &mut consumers {
        let name = consumer.name.clone();
        let (seq, ()) = consumer.hold.transact(|db| db.advance(&name, start)).expect("it is registered");
        made.push((seq, Vec::new()));
    }
    let mut key = 0u32;
    for step in 0..steps {
        let at = format!("seed {seed}, cap {cap}, step {step}");
        match drawn.below(11) {
            // Aimed at a consumer that has caught up: a commit of many records just after its cursor, then
            // checkpoints, so that the journal may come to begin inside that commit, as a trim deletes whole
            // segments and a commit may lie across them.
            10 => {
                // Every consumer, so that the oldest cursor is just before it.
                let caught_up = consumers.iter().all(|consumer| consumer.cursor == writer.lock_file().committed());
                if !caught_up {
                    continue;
                }
                let keys: Vec<Vec<u8>> = (0..8)
                    .map(|_| {
                        key += 1;
                        key.to_be_bytes().to_vec()
                    })
                    .collect();
                let (seq, ()) = writer
                    .transact(|db| {
                        for key in &keys {
                            db.put(b"t", key, &vec![key[3]; 300 << 10])?;
                        }
                        Ok(())
                    })
                    .unwrap_or_else(|failed| panic!("{at}: {failed:?}"));
                made.push((seq, keys));
                writer.checkpoint().expect("it is taken");
                let (seq, ()) = writer
                    .transact(|db| db.put(b"t", b"small", b"v").map(|_| ()))
                    .unwrap_or_else(|failed| panic!("{at}: {failed:?}"));
                made.push((seq, vec![b"small".to_vec()]));
                writer.checkpoint().expect("it is taken");
                seen.aimed += 1;
            }
            // The writer commits: a few small puts, or four values of 300 KiB, more than a journal record holds, so
            // that the commit is parts and then its commit record, which a trim may cut between.
            0..=3 => {
                let large = drawn.once_in(4);
                let count = if large { 4 } else { 1 + drawn.below(3) };
                let keys: Vec<Vec<u8>> = (0..count)
                    .map(|_| {
                        key += 1;
                        key.to_be_bytes().to_vec()
                    })
                    .collect();
                let (seq, ()) = writer
                    .transact(|db| {
                        for key in &keys {
                            let value = if large { vec![key[3]; 300 << 10] } else { key.clone() };
                            db.put(b"t", key, &value)?;
                        }
                        Ok(())
                    })
                    .unwrap_or_else(|failed| panic!("{at}: {failed:?}"));
                seen.large += u64::from(large);
                made.push((seq, keys));
            }
            // A checkpoint, which trims what the checkpoints and the cursors no longer need.
            4 => {
                let before = writer.system().segments().expect("listed").len();
                writer.checkpoint().expect("it is taken");
                let after = writer.system().segments().expect("listed").len();
                seen.trimmed += u64::from(after < before);
            }
            // A consumer reads after its cursor.
            _ => {
                let consumer = &mut consumers[drawn.below(2) as usize];
                let committed = consumer.hold.lock_file().committed();
                match consumer.hold.changes(consumer.cursor).expect("the journal is read") {
                    Some(changes) => {
                        seen.given += 1;
                        let expected: Vec<Seq> = made
                            .iter()
                            .map(|(seq, _)| *seq)
                            .filter(|seq| *seq > consumer.cursor && *seq <= committed)
                            .collect();
                        let given: Vec<Seq> = changes.iter().map(|(seq, _)| *seq).collect();
                        assert_eq!(given, expected, "{at}: every commit after {:?}, and no other", consumer.cursor);
                        for (seq, changed) in &changes {
                            let keys = &made.iter().find(|(made, _)| made == seq).expect("it was made").1;
                            for key in keys {
                                let mut put = Ranges::new();
                                put.key(b"t", key);
                                assert!(
                                    changed.meets(&put),
                                    "{at}: {seq:?} put {key:?}, and says it changed {changed:?}"
                                );
                            }
                        }
                        let Some(last) = given.last().copied() else { continue };
                        // Dies before committing what it derived: it reads again from its cursor, as it was.
                        if drawn.once_in(5) {
                            seen.died += 1;
                            continue;
                        }
                        for seq in &given {
                            assert!(consumer.processed.insert(*seq), "{at}: {seq:?} processed twice");
                        }
                        let name = consumer.name.clone();
                        let (seq, ()) = consumer
                            .hold
                            .transact(|db| {
                                db.put(b"derived", &name, &last.to_bytes())?;
                                db.advance(&name, last)
                            })
                            .unwrap_or_else(|failed| panic!("{at}: {failed:?}"));
                        made.push((seq, Vec::new()));
                        consumer.cursor = last;
                    }
                    None => {
                        seen.behind += 1;
                        assert!(cap < 1_000, "{at}: a cursor within the cap was told the journal no longer holds it");
                        // Rebuilt in the write that puts the cursor where that write reads from.
                        let name = consumer.name.clone();
                        let (seq, base) = consumer
                            .hold
                            .transact(|db| {
                                let base = db.seq(At::Newest)?;
                                db.put(b"derived", &name, &base.to_bytes())?;
                                db.advance(&name, base)?;
                                Ok(base)
                            })
                            .unwrap_or_else(|failed| panic!("{at}: {failed:?}"));
                        seen.rebuilt += 1;
                        made.push((seq, Vec::new()));
                        consumer.cursor = base;
                        consumer.rebuilt_past = base;
                    }
                }
                // No commit at or before the cursor was passed unseen.
                for (seq, _) in &made {
                    if *seq <= consumer.cursor {
                        assert!(
                            consumer.processed.contains(seq) || *seq <= consumer.rebuilt_past,
                            "{at}: the cursor is at {:?}, past {seq:?}, neither processed nor rebuilt past",
                            consumer.cursor
                        );
                    }
                }
            }
        }
    }
}

// holds: feed.passes-nothing
#[test]
fn a_consumer_is_given_every_commit_after_its_cursor_once_or_told_and_never_within_the_cap() {
    let mut seen = Seen::default();
    for seed in 1..=8 {
        run(seed, 160, 10_000, &mut seen);
    }
    assert!(seen.given > 150 && seen.large > 30 && seen.trimmed > 8 && seen.died > 8, "{seen:?}");
    assert_eq!(seen.behind, 0, "{seen:?}");
}

/// A cap of a segment or two: consumers fall behind it, are told so, and rebuild, and still pass nothing.
// holds: feed.passes-nothing
#[test]
fn past_the_cap_a_consumer_is_told_so_and_rebuilds_passing_nothing() {
    let mut seen = Seen::default();
    for seed in 1..=8 {
        for cap in [0, 1, 2] {
            run(seed, 160, cap, &mut seen);
        }
    }
    assert!(seen.given > 300 && seen.behind > 10 && seen.rebuilt > 10, "{seen:?}");
}

/// A watcher that registers no cursor, reading what changed after the newest commit it saw, while a writer commits,
/// some commits larger than a journal record, and checkpoints, trimming the journal to the checkpoints alone: each
/// read is every commit after, each with ranges meeting every key it put, or is told the journal no longer holds
/// them. A trim deletes whole segments, and a commit of many records may lie across them, so that the journal can
/// begin inside the very commit after the one the watcher saw.
// holds: feed.passes-nothing
#[test]
fn a_watcher_is_given_every_commit_after_what_it_saw_whole_or_told() {
    let (mut given, mut behind, mut large) = (0, 0, 0);
    for seed in 1..=40 {
        let machine = Machine::new();
        let mut drawn = Drawn::new(seed);
        let mut writer = Hold::make(machine.process(), 4096, WHICH, LEAST, 1).expect("it is made");
        let mut watcher = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
        let mut made: Vec<(Seq, Vec<Vec<u8>>)> = Vec::new();
        let mut seen = writer.lock_file().committed();
        let mut key = 0u32;
        for step in 0..60 {
            let at = format!("seed {seed}, step {step}");
            match drawn.below(6) {
                0..=2 => {
                    let many = drawn.once_in(3);
                    let count = if many { 2 + drawn.below(7) } else { 1 };
                    let keys: Vec<Vec<u8>> = (0..count)
                        .map(|_| {
                            key += 1;
                            key.to_be_bytes().to_vec()
                        })
                        .collect();
                    let (seq, ()) = writer
                        .transact(|db| {
                            for key in &keys {
                                let value = if many { vec![key[3]; 400 << 10] } else { key.clone() };
                                db.put(b"t", key, &value)?;
                            }
                            Ok(())
                        })
                        .unwrap_or_else(|failed| panic!("{at}: {failed:?}"));
                    large += u64::from(many);
                    made.push((seq, keys));
                }
                3 => drop(writer.checkpoint().expect("it is taken")),
                // It looks at the newest commit, as a watch read now would.
                4 => seen = watcher.lock_file().committed(),
                _ => {
                    let committed = watcher.lock_file().committed();
                    let Some(changes) = watcher.changes(seen).expect("the journal is read") else {
                        behind += 1;
                        seen = committed;
                        continue;
                    };
                    given += 1;
                    let expected: Vec<Seq> =
                        made.iter().map(|(seq, _)| *seq).filter(|seq| *seq > seen && *seq <= committed).collect();
                    let got: Vec<Seq> = changes.iter().map(|(seq, _)| *seq).collect();
                    assert_eq!(got, expected, "{at}: every commit after {seen:?}, and no other");
                    for (seq, changed) in &changes {
                        for key in &made.iter().find(|(made, _)| made == seq).expect("it was made").1 {
                            let mut put = Ranges::new();
                            put.key(b"t", key);
                            assert!(changed.meets(&put), "{at}: {seq:?} put {key:?}, and is told as {changed:?}");
                        }
                    }
                }
            }
        }
    }
    assert!(given > 300 && behind > 10 && large > 100, "{given} given, {behind} behind, {large} large");
}
