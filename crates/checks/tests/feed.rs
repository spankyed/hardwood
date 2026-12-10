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
use hardwood_kernel::commit::{Durability, Error, Hold};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::System;
use hardwood_kernel::tracked::Ranges;
use hardwood_kernel::tree::{self, At};
use hardwood_sim::Syncing;
use hardwood_sim::machine::{Machine, Name, Process};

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
        let (seq, ()) = consumer.hold.transact(|db| db.advance(&name, None, start)).expect("it is registered");
        made.push((seq, Vec::new()));
    }
    let mut key = 0u32;
    for step in 0..steps {
        let at = format!("seed {seed}, cap {cap}, step {step}");
        match drawn.below(10) {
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
                        let cursor = consumer.cursor;
                        let (seq, ()) = consumer
                            .hold
                            .transact(|db| {
                                db.put(b"derived", &name, &last.to_bytes())?;
                                db.advance(&name, Some(cursor), last)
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
                        let cursor = consumer.cursor;
                        let (seq, base) = consumer
                            .hold
                            .transact(|db| {
                                let base = db.seq(At::Newest)?;
                                db.put(b"derived", &name, &base.to_bytes())?;
                                db.advance(&name, Some(cursor), base)?;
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

/// A consumer, in the loss: its name, its hold, the cursor it believes the database has, and how far it has read,
/// which may be past that by commits that put nothing it is for, its own among them.
struct Lossy {
    name: Vec<u8>,
    hold: Hold<Process>,
    remembered: Option<Seq>,
    read_to: Seq,
}

/// Its stored cursor, in the newest commit.
fn stored(hold: &mut Hold<Process>, name: &[u8]) -> Option<Seq> {
    hold.tree().cursors(At::Newest).expect("read").into_iter().find(|(held, _)| held == name).map(|(_, seq)| seq)
}

impl Lossy {
    /// Read after its remembered cursor and store what it derived, a row for each commit given that `put` nothing
    /// into another tree, until it is at the newest. Told its cursor moved, or that a commit is not of the history
    /// any more, it goes on from the cursor the database has. Say how many times it was refused.
    fn catch_up(&mut self, at: &str) -> u32 {
        let mut refused = 0;
        let mut looked = 0;
        loop {
            assert!(looked < LOOKS, "{at}: read on {LOOKS} times and not at the newest");
            looked += 1;
            self.hold.catch_up().unwrap_or_else(|failed| panic!("{at}: {failed:?}"));
            let Some(changes) = self.hold.changes(self.read_to).expect("the journal is read") else {
                panic!("{at}: told it is behind, in a journal nothing trimmed")
            };
            let Some(&(last, _)) = changes.last() else { return refused };
            let given: Vec<Seq> = changes.iter().filter(|(_, changed)| writes(changed)).map(|(seq, _)| *seq).collect();
            if given.is_empty() {
                self.read_to = last;
                continue;
            }
            let name = self.name.clone();
            let cursor = self.remembered;
            let stored_by = self.hold.transact(|db| {
                for seq in &given {
                    let row = [name.as_slice(), &seq.to_bytes()].concat();
                    db.put(b"derived", &row, b"")?;
                }
                db.advance(&name, cursor, last)
            });
            match stored_by {
                Ok(_) => {
                    self.remembered = Some(last);
                    self.read_to = last;
                }
                Err(Error::Tree(tree::Error::CursorMoved | tree::Error::NotInHistory { .. })) => {
                    refused += 1;
                    self.remembered = stored(&mut self.hold, &name);
                    self.read_to = self.remembered.unwrap_or(Seq::NONE);
                }
                Err(other) => panic!("{at}: {other:?}"),
            }
            assert!(refused <= 8, "{at}: refused again and again");
        }
    }
}

/// The most times a consumer reads on before it is at the newest, and not for ever if reading never ends: each time
/// it is refused (at most 8) or goes on past at least one commit, and the most any catch-up here takes is 4.
const LOOKS: u32 = 64;

/// Whether a commit's ranges name a key put into `t`, which only the writer does.
fn writes(changed: &Ranges) -> bool {
    changed.of_trees().any(|(tree, _)| tree == b"t")
}

/// Commits that are published and not durable, read by consumers, and then lost: a sync fails as Linux's does, the
/// system lets go of what it gave up on, and the recovery comes to the last commit the medium has. One consumer had
/// not stored what it derived, one had stored it in a commit that was lost with the cursor, and one read nothing
/// before. Each goes on: the store of what was derived from a commit that is gone is refused, and a consumer that
/// remembers a cursor the database no longer has is refused and reads again from the one it has. At the end each
/// writer's commit that is kept is derived from once, and none that is lost.
// holds: feed.passes-nothing
#[test]
fn what_is_derived_from_a_lost_commit_is_never_stored() {
    let (mut lost_commits, mut refusals, mut kept_after_sync) = (0, 0, 0);
    for seed in 0..48u64 {
        let at = format!("seed {seed}");
        let mut drawn = Drawn::new(seed);
        let machine = Machine::new();
        machine.draw_from(seed);
        let mut writer = Hold::make(machine.process(), 4096, WHICH, LEAST, 1).expect("it is made");
        let hold = |machine: &Machine| Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
        let name = |n: u8| vec![b'c', n];
        let mut consumers: Vec<Lossy> = (0..3u8)
            .map(|n| Lossy { name: name(n), hold: hold(&machine), remembered: None, read_to: Seq::NONE })
            .collect();
        let (mut made, mut key) = (Vec::new(), 0u64);
        let mut commit = |hold: &mut Hold<Process>, made: &mut Vec<Seq>| {
            key += 1;
            let (seq, _) = hold.transact(|db| db.put(b"t", &key.to_be_bytes(), &[7; 300])).expect("it is committed");
            made.push(seq);
        };
        for _ in 0..1 + drawn.below(3) {
            commit(&mut writer, &mut made);
        }
        // Every consumer reads, stores and moves its cursor, and the whole is made durable.
        for consumer in &mut consumers {
            consumer.catch_up(&at);
        }
        writer.sync().expect("it syncs");
        // Commits not made durable, which the consumers read. The first stores nothing yet; the second stores, in
        // commits that are not durable either; the third reads nothing.
        for _ in 0..1 + drawn.below(6) {
            commit(&mut writer, &mut made);
        }
        let pending = {
            let first = &mut consumers[0];
            first.hold.catch_up().expect("caught up");
            first.hold.changes(first.read_to).expect("read")
        };
        consumers[1].catch_up(&at);
        for _ in 0..drawn.below(3) {
            commit(&mut writer, &mut made);
        }
        // The sync that fails, what the system gave up on let go of, and the recovery.
        machine.sync_as(Syncing::AsLinux);
        machine.refuse_next_sync(Name::Segment(0));
        assert_eq!(writer.sync(), Err(Error::Poisoned), "{at}");
        machine.sync_as(Syncing::Refused);
        machine.evict(Name::Segment(0));
        writer.recover().unwrap_or_else(|failed| panic!("{at}: {failed:?}"));
        for consumer in &mut consumers {
            consumer.hold = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it attaches again");
        }
        let lost: Vec<Seq> = made.iter().copied().filter(|seq| writer.durable(*seq) == Ok(Durability::Lost)).collect();
        lost_commits += lost.len();
        kept_after_sync += usize::from(lost.is_empty());
        // What the first consumer had read, and not stored: stored now, if a commit it read is gone, it is refused.
        if let Some(pending) = pending
            && let Some(&(last, _)) = pending.last()
        {
            let name = consumers[0].name.clone();
            let remembered = consumers[0].remembered;
            let given: Vec<Seq> = pending.iter().filter(|(_, changed)| writes(changed)).map(|(seq, _)| *seq).collect();
            let stored_by = consumers[0].hold.transact(|db| {
                for seq in &given {
                    db.put(b"derived", &[name.as_slice(), &seq.to_bytes()].concat(), b"")?;
                }
                db.advance(&name, remembered, last)
            });
            let gone = lost.contains(&last);
            match &stored_by {
                Err(Error::Tree(tree::Error::NotInHistory { .. })) => assert!(gone, "{at}: {stored_by:?}"),
                Ok(_) => assert!(!gone, "{at}: {last:?} is lost and its cursor was moved to it"),
                other => panic!("{at}: {other:?}"),
            }
            refusals += u32::from(stored_by.is_err());
            consumers[0].remembered = stored_by.map(|_| last).ok().or(stored(&mut consumers[0].hold, &name));
            consumers[0].read_to = consumers[0].remembered.unwrap_or(Seq::NONE);
        }
        // Each goes on from what it remembers: the second's is of a cursor that may be lost with what it derived.
        for consumer in &mut consumers {
            refusals += consumer.catch_up(&at);
        }
        commit(&mut writer, &mut made);
        for consumer in &mut consumers {
            refusals += consumer.catch_up(&at);
        }
        // Each commit that is kept is derived from once by each, none that is lost, in the newest commit.
        let kept: Vec<Seq> = made.iter().copied().filter(|seq| !lost.contains(seq)).collect();
        let mut opened = hold(&machine);
        opened.catch_up().expect("caught up");
        let all = (std::ops::Bound::Unbounded, std::ops::Bound::Unbounded);
        let derived = opened.tree().scan(At::Newest, b"derived", &all, false, usize::MAX).expect("read");
        for consumer in &consumers {
            let rows: Vec<Vec<u8>> =
                derived.iter().filter(|(key, _)| key.starts_with(&consumer.name)).map(|(key, _)| key.clone()).collect();
            let wanted: Vec<Vec<u8>> =
                kept.iter().map(|seq| [consumer.name.as_slice(), &seq.to_bytes()].concat()).collect();
            let missing: Vec<&Vec<u8>> = wanted.iter().filter(|row| !rows.contains(row)).collect();
            let beyond: Vec<&Vec<u8>> = rows.iter().filter(|row| !wanted.contains(row)).collect();
            assert!(
                missing.is_empty() && beyond.is_empty(),
                "{at}: {:?}: missing {missing:?}, of lost {beyond:?}",
                consumer.name
            );
        }
    }
    assert!(
        lost_commits > 60 && refusals > 8 && kept_after_sync < 40,
        "{lost_commits} lost, {refusals} refusals, {kept_after_sync} runs that lost nothing"
    );
}
