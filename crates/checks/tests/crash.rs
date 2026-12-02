//! The kernel crashed at random and opened again, held to what the contract lets a crash leave.
//!
//! A run makes a database on the simulated machine and draws from a seed: transactions of puts and deletes,
//! syncs, checkpoints, and crashes of two kinds, a loss of power (`Machine::restart`, after which every file is
//! one of what a crash may leave of it) and every process dying with the machine up (the page cache kept). After
//! each crash a new process opens the database. What it opens to must be the state some commit left, whole, no
//! older than the newest one a sync said was durable: `commit.durable-prefix`, held against the reference
//! (`Reference::may_open_to`). The run then goes on from there, as the reference does.

use std::collections::BTreeMap;
use std::ops::Bound;

use hardwood_checks::Drawn;
use hardwood_format::seq::Seq;
use hardwood_kernel::commit::Hold;
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::System;
use hardwood_kernel::tree::At;
use hardwood_reference::{Answer, Op, Reference};
use hardwood_sim::machine::{Machine, Process};

const WHICH: [u8; 16] = *b"crashed and back";
const PAGE: u32 = 4096;

fn lift(key: &[u8], value: &[u8]) -> u128 {
    u128::from_le_bytes(hardwood_format::hash::Blake3::of(&[key, value].concat()))
}

/// Each tree's name and its rows in order.
type Trees = Vec<(Vec<u8>, Vec<(Vec<u8>, Vec<u8>)>)>;

/// Every tree the hold's newest commit has, and its rows in order.
fn state_of(hold: &mut Hold<Process>) -> Trees {
    let db = hold.tree();
    let names = db.trees(At::Newest).expect("the trees are listed");
    // A name that begins with a zero byte is the kernel's own (the epochs tree), which the door does not show.
    names
        .into_iter()
        .filter(|name| name.first() != Some(&0))
        .map(|name| {
            let all = (Bound::Unbounded, Bound::Unbounded);
            let rows = db.scan(At::Newest, &name, &all, false, usize::MAX).expect("the tree is read");
            (name.to_vec(), rows.into_iter().map(|(key, value)| (key.to_vec(), value.to_vec())).collect())
        })
        .collect()
}

/// What the reference says commit `number` left, in the same form.
fn reference_state(reference: &Reference, number: u64) -> Trees {
    let state = reference.state(number).expect("a commit a crash may open to");
    state.into_iter().map(|(name, _, rows)| (name, rows)).collect()
}

/// The newest of the reference's commits at or before `seq`: what the kernel's commit of that number left, since
/// the kernel's own commits (an epoch's) change no tree.
fn number_at(commits: &BTreeMap<Seq, u64>, seq: Seq) -> u64 {
    commits.range(..=seq).next_back().map_or(0, |(_, number)| *number)
}

/// What a run did, to know it reached what it is for.
#[derive(Default)]
struct Seen {
    power: u64,
    deaths: u64,
    went_back: u64,
    checkpoints: u64,
}

fn run(seed: u64, steps: usize, seen: &mut Seen) {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let mut reference = Reference::new(lift);
    // The kernel's sequence number of each of the reference's commits.
    let mut commits: BTreeMap<Seq, u64> = BTreeMap::new();
    let mut drawn = Drawn::new(seed);
    for step in 0..steps {
        let said = |what: &str| format!("seed {seed}, step {step}: {what}");
        match drawn.below(20) {
            0..=13 => {
                // A transaction of a few puts and deletes, on a few trees over a few keys.
                let mut ops = Vec::new();
                for _ in 0..1 + drawn.below(4) {
                    let tree = format!("t{}", drawn.below(3)).into_bytes();
                    let key = format!("k{:02}", drawn.below(24)).into_bytes();
                    if drawn.once_in(4) {
                        ops.push(Op::Delete { tree, key });
                    } else {
                        let value = vec![b'a' + drawn.below(26) as u8; 1 + drawn.below(60) as usize];
                        ops.push(Op::Put { tree, key, value });
                    }
                }
                let done = hold.transact(|db| {
                    for op in &ops {
                        match op {
                            Op::Put { tree, key, value } => {
                                db.put(tree, key, value)?;
                            }
                            Op::Delete { tree, key } => {
                                db.delete(tree, key)?;
                            }
                            _ => unreachable!("only puts and deletes are drawn"),
                        }
                    }
                    Ok(())
                });
                let (seq, ()) =
                    done.unwrap_or_else(|failed| panic!("{}", said(&format!("a commit failed: {failed:?}"))));
                assert_eq!(reference.ask(&Op::Begin), Answer::Done);
                for op in &ops {
                    let _ = reference.ask(op);
                }
                let Answer::Committed(number) = reference.ask(&Op::Commit) else { panic!("{}", said("no commit")) };
                commits.insert(seq, number);
            }
            14..=15 => {
                let durable =
                    hold.sync().unwrap_or_else(|failed| panic!("{}", said(&format!("a sync failed: {failed:?}"))));
                reference.acknowledged(number_at(&commits, durable));
            }
            16 => {
                if hold.checkpoint().unwrap_or_else(|failed| panic!("{}", said(&format!("{failed:?}")))).is_some() {
                    seen.checkpoints += 1;
                }
            }
            _ => {
                // A crash, of one kind or the other, and a new process opens the database.
                let power = drawn.once_in(2);
                let dying = hold.system().me();
                drop(hold);
                if power {
                    machine.restart(drawn.number());
                    seen.power += 1;
                } else {
                    machine.kill(dying);
                    for (lock, process) in machine.held_by_the_dead() {
                        machine.let_go(lock, process);
                    }
                    seen.deaths += 1;
                }
                let before = reference.newest();
                hold = Hold::open(machine.process(), WHICH, LEAST)
                    .unwrap_or_else(|failed| panic!("{}", said(&format!("it does not open: {failed:?}"))));
                let seq = hold.lock_file().committed();
                let number = number_at(&commits, seq);
                assert!(
                    reference.may_open_to().contains(&number),
                    "{}",
                    said(&format!(
                        "it opened to commit {number} ({seq:?}), and a crash may open to {:?}",
                        reference.may_open_to()
                    ))
                );
                assert_eq!(
                    state_of(&mut hold),
                    reference_state(&reference, number),
                    "{}",
                    said(&format!("commit {number}"))
                );
                seen.went_back += u64::from(number < before);
                reference.recovered_to(number);
                commits.retain(|kept, _| *kept <= seq);
                if power {
                    // Read from the medium, so on it.
                    reference.acknowledged(number);
                }
            }
        }
    }
}

// holds: commit.durable-prefix
#[test]
fn any_crash_opens_to_a_committed_prefix_no_older_than_the_last_durable_acknowledgement() {
    let mut seen = Seen::default();
    for seed in 0..60 {
        run(seed, 120, &mut seen);
    }
    assert!(seen.power > 50 && seen.deaths > 50, "{} losses of power and {} deaths", seen.power, seen.deaths);
    assert!(seen.went_back > 10, "only {} crashes took the database back", seen.went_back);
    assert!(seen.checkpoints > 20, "only {} checkpoints", seen.checkpoints);
}
