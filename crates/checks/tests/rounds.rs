//! What one round of waiting for durability asks the system (`cost.one-sync-a-round`): a sync of each journal segment
//! the commits it makes durable, or the seal a roll writes before them, were written to, once, and of the data file
//! none, however many commits that is; a commit asks
//! for no sync of its own; and a checkpoint's syncs are the checkpoint's. Every call a process makes is counted by its
//! kind and by the file it is of ([`counted::Counted`]), over drawn commits, in a journal of one segment and of several.

use crate::counted;

use std::collections::{BTreeMap, BTreeSet};

use hardwood_checks::Drawn;
use hardwood_kernel::commit::Hold;
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::System;
use hardwood_sim::machine::Machine;

use counted::{Counted, Of};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;

/// Each call asked, by what it is and what it is of.
type Calls = BTreeMap<String, u64>;

/// Of what was asked, the syncs, and the calls that change a file or the directory: what the claim is of. Reads,
/// locks and the shared memory's calls are left out.
fn syncs_and_changes(asked: &Calls) -> Calls {
    let changes = ["sync ", "write ", "grow ", "punch ", "cut ", "delete ", "sync directory"];
    asked
        .iter()
        .filter(|(call, _)| changes.iter().any(|kind| call.starts_with(kind)))
        .map(|(c, n)| (c.clone(), *n))
        .collect()
}

/// What a round asks once its sync returns, every commit durable and no record yet carrying that (D2c): one write of
/// the newest segment, the record that vouches, which the round does not sync.
fn vouch(newest: u64) -> Calls {
    Calls::from([(format!("write segment {newest}"), 1)])
}

/// `calls` with `more` added to them.
fn with(mut calls: Calls, more: Calls) -> Calls {
    for (call, n) in more {
        *calls.entry(call).or_insert(0) += n;
    }
    calls
}

fn syncs(asked: &Calls) -> Calls {
    asked.iter().filter(|(call, _)| call.starts_with("sync ")).map(|(c, n)| (c.clone(), *n)).collect()
}

/// A database whose every call is counted, its first round taken so that what making it wrote is durable.
fn made() -> (Machine, Hold<Counted>, Of) {
    let machine = Machine::new();
    let (counted, _, asked) = Counted::by_file(machine.process());
    let mut hold = Hold::make(counted, PAGE, WHICH, LEAST, 1).expect("it is made");
    hold.sync().expect("it syncs");
    asked.borrow_mut().clear();
    (machine, hold, asked)
}

/// A drawn commit: a few rows, now and then one past a segment's room so that the journal rolls on.
fn commit(hold: &mut Hold<Counted>, drawn: &mut Drawn, large: bool) {
    let rows = 1 + drawn.below(8);
    let base = drawn.below(10_000) as u32;
    hold.transact(|db| {
        for n in 0..rows as u32 {
            let len = if large && n == 0 { 300 << 10 } else { 20 + drawn.below(200) as usize };
            db.put(b"t", &(base + n).to_be_bytes(), &vec![n as u8; len])?;
        }
        Ok(())
    })
    .expect("it is committed");
}

/// The segments the journal has, as the machine lists them.
fn segments(machine: &Machine) -> Vec<u64> {
    machine.process().segments().expect("listed")
}

/// Rounds over drawn commits, 1 to 100 of them, in a journal of one segment: each asks one sync, of that segment, and
/// nothing else that syncs or changes a file, the data file above all, but the record that vouches for what it made
/// durable, written after it and not synced ([`vouch`]); and no commit asks for a sync of its own.
// holds: cost.one-sync-a-round
#[test]
fn a_round_syncs_the_one_segment_once_however_many_commits_and_a_commit_syncs_nothing() {
    for seed in 0..20 {
        let (machine, mut hold, asked) = made();
        let mut drawn = Drawn::new(seed);
        for round in 0..4 {
            let commits = [1, 10, 100, 1 + drawn.below(60)][round];
            for _ in 0..commits {
                commit(&mut hold, &mut drawn, false);
            }
            let committing = asked.take();
            assert_eq!(syncs(&committing), Calls::new(), "seed {seed}, round {round}: {commits} commits synced");
            let committed = hold.lock_file().committed();
            assert_eq!(hold.sync(), Ok(committed), "the round makes every commit durable");
            let round_asked = asked.take();
            let [only] = segments(&machine)[..] else { panic!("seed {seed}: the journal is one segment") };
            let expected = with(Calls::from([(format!("sync segment {only}"), 1)]), vouch(only));
            assert_eq!(syncs_and_changes(&round_asked), expected, "seed {seed}, round {round}: {round_asked:?}");
        }
    }
}

/// A round whose commits lie in several segments, the journal rolled on by records past a segment's room: it syncs
/// once each segment written to since the round before, and nothing else. Those are the segments its commits lie in,
/// and the one the round before ended in, which a roll leaves the seal in that says where it ends: when the round's
/// first commit does not fit there, the seal is all of the round that segment holds, and it is synced for that. A
/// segment a round before made durable, and wrote nothing to since, it does not sync again.
// holds: cost.one-sync-a-round
#[test]
fn a_round_over_commits_in_several_segments_syncs_each_segment_written_to_once() {
    let (mut several, mut sealed_only) = (0, 0);
    for seed in 0..20 {
        let (machine, mut hold, asked) = made();
        let mut drawn = Drawn::new(seed);
        for round in 0..3 {
            let last = *segments(&machine).last().expect("a segment");
            asked.take();
            let mut first_rolled = false;
            for n in 0..2 + drawn.below(5) {
                commit(&mut hold, &mut drawn, n % 2 == 0);
                if n == 0 {
                    first_rolled = segments(&machine).last().is_some_and(|newest| *newest > last);
                }
            }
            let committing = asked.take();
            let after = segments(&machine);
            let committed = hold.lock_file().committed();
            assert_eq!(hold.sync(), Ok(committed), "the round makes every commit durable");
            let round_asked = asked.take();
            // Written to since the round before: the segment it ended in, and every one made since.
            let written_to: BTreeSet<u64> = after.iter().copied().filter(|segment| *segment >= last).collect();
            several += usize::from(written_to.len() > 1);
            if first_rolled {
                // The first commit did not fit, and went to the next segment: the one the round before ended in
                // was written once, by the seal.
                sealed_only += 1;
                let sealed = committing.get(&format!("write segment {last}")).copied();
                assert_eq!(sealed, Some(1), "seed {seed}, round {round}: segment {last} holds the seal alone");
            }
            // The record that vouches, written to the newest segment after the syncs: a change, and not synced.
            let newest = *after.last().expect("a segment");
            let mut syncs_of = syncs_and_changes(&round_asked);
            assert_eq!(syncs_of.remove(&format!("write segment {newest}")), Some(1), "seed {seed}, round {round}");
            assert!(
                syncs_of.iter().all(|(call, n)| call.starts_with("sync segment ") && *n == 1),
                "seed {seed}, round {round}: segments only, each once: {round_asked:?}"
            );
            let synced: BTreeSet<u64> = syncs_of
                .keys()
                .filter_map(|call| call.strip_prefix("sync segment ").map(|number| number.parse().expect("a number")))
                .collect();
            assert_eq!(synced, written_to, "seed {seed}, round {round}: segments {after:?}, the last before {last}");
        }
    }
    assert!(several >= 20, "a round's commits lay in more than one segment in only {several} rounds");
    assert!(sealed_only >= 5, "a round's first commit rolled past the last segment in only {sealed_only} rounds");
    eprintln!("rounds: of 60, {several} wrote more than one segment, {sealed_only} left the last only its seal");
}

/// A checkpoint between commits and the round after: the checkpoint's syncs are its own, the data file once among
/// them, and the round after it syncs no data file and no file twice, and writes only the record that vouches.
// holds: cost.one-sync-a-round
#[test]
fn a_checkpoint_s_syncs_are_its_own_and_the_round_after_it_syncs_no_data_file() {
    for seed in 0..20 {
        let (machine, mut hold, asked) = made();
        let mut drawn = Drawn::new(seed);
        for _ in 0..1 + drawn.below(30) {
            commit(&mut hold, &mut drawn, false);
        }
        asked.take();
        assert!(hold.checkpoint().expect("it is taken").is_some());
        let checkpointing = asked.take();
        assert_eq!(syncs(&checkpointing).get("sync data"), Some(&1), "seed {seed}: {checkpointing:?}");
        for _ in 0..1 + drawn.below(30) {
            commit(&mut hold, &mut drawn, false);
        }
        asked.take();
        let committed = hold.lock_file().committed();
        assert_eq!(hold.sync(), Ok(committed));
        let round = asked.take();
        let [only] = segments(&machine)[..] else { panic!("seed {seed}: the journal is one segment") };
        let expected = with(Calls::from([(format!("sync segment {only}"), 1)]), vouch(only));
        assert_eq!(syncs_and_changes(&round), expected, "seed {seed}");
    }
}
