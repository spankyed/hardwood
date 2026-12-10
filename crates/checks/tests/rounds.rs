//! What one round of waiting for durability asks the system (`cost.one-sync-a-round`): a sync of each journal segment
//! the commits it makes durable lie in, once, and of the data file none, however many commits that is; a commit asks
//! for no sync of its own; and a checkpoint's syncs are the checkpoint's. Every call a process makes is counted by its
//! kind and by the file it is of ([`counted::Counted`]), over drawn commits, in a journal of one segment and of several.

mod counted;

use std::collections::BTreeMap;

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
/// nothing else that syncs or changes a file, the data file above all; and no commit asks for a sync of its own.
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
            let expected = Calls::from([(format!("sync segment {only}"), 1)]);
            assert_eq!(syncs_and_changes(&round_asked), expected, "seed {seed}, round {round}: {round_asked:?}");
        }
    }
}

/// A round whose commits lie in several segments, the journal rolled on by records past a segment's room: it syncs
/// each segment its commits lie in once, and nothing else; a segment whose commits a round before made durable it
/// does not sync again.
// holds: cost.one-sync-a-round
#[test]
fn a_round_over_commits_in_several_segments_syncs_each_of_them_once() {
    let mut several = 0;
    for seed in 0..20 {
        let (machine, mut hold, asked) = made();
        let mut drawn = Drawn::new(seed);
        for round in 0..3 {
            let before = segments(&machine);
            let last = *before.last().expect("a segment");
            for n in 0..2 + drawn.below(5) {
                commit(&mut hold, &mut drawn, n % 2 == 0);
            }
            let after = segments(&machine);
            asked.take();
            let committed = hold.lock_file().committed();
            assert_eq!(hold.sync(), Ok(committed), "the round makes every commit durable");
            let round_asked = asked.take();
            // The commits lie in the segment the round before ended in, and every one made since.
            let lie_in: Vec<u64> = after.iter().copied().filter(|segment| *segment >= last).collect();
            several += usize::from(lie_in.len() > 1);
            let syncs_of = syncs_and_changes(&round_asked);
            let synced: Vec<u64> = syncs_of
                .iter()
                .filter_map(|(call, n)| {
                    assert_eq!(*n, 1, "seed {seed}, round {round}: {call} asked {n} times");
                    call.strip_prefix("sync segment ").map(|number| number.parse().expect("a number"))
                })
                .collect();
            assert!(
                syncs_of.keys().all(|call| call.starts_with("sync segment ")),
                "seed {seed}, round {round}: only segments are synced: {round_asked:?}"
            );
            assert_eq!(synced, lie_in, "seed {seed}, round {round}: segments {after:?}, the last before {last}");
        }
    }
    assert!(several >= 20, "a round's commits lay in more than one segment in only {several} rounds");
}

/// A checkpoint between commits and the round after: the checkpoint's syncs are its own, the data file once among
/// them, and the round after it syncs no data file and no file twice.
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
        assert_eq!(syncs_and_changes(&round), Calls::from([(format!("sync segment {only}"), 1)]), "seed {seed}");
    }
}
