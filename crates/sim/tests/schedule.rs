//! The schedule held to what it is for: processes that interleave at every call, die at any call (inside a
//! write too), sleep until something changes, and are found when none can wake.

use hardwood_kernel::system::{File, How, Lock, Shared, System};
use hardwood_sim::machine::{Machine, Name, Process};
use hardwood_sim::schedule::{self, Deaths, Ended, Outcome, Part};

/// Each process adds one to a word `times` times, by a load and then a store: not whole.
fn adders(times: u64, whole: bool) -> Vec<Part> {
    (0..2)
        .map(|_| -> Part {
            Box::new(move |process: &mut Process| {
                let words = process.shared(1).expect("made");
                for _ in 0..times {
                    if whole {
                        let _ = words.add(0, 1);
                    } else {
                        let held = words.load(0);
                        words.store(0, held + 1);
                    }
                }
            })
        })
        .collect()
}

/// What the first word holds, read by a process of the check's own, once the run is over.
fn total(machine: &Machine) -> u64 {
    total_of(machine, 1)
}

fn total_of(machine: &Machine, words: usize) -> u64 {
    let mut reader = machine.process();
    reader.shared(words).expect("there").load(0)
}

/// Two processes that load and store are interleaved between the two, so some seed loses an add; with a whole
/// add none does. So the schedule does put another process between two calls of one.
#[test]
fn processes_are_interleaved_between_any_two_calls() {
    let mut lost = false;
    for seed in 0..64 {
        let machine = Machine::new();
        let outcome = schedule::run(&machine, seed, Deaths::None, adders(5, false));
        assert!(outcome.finding.is_none(), "seed {seed}: {:?}", outcome.finding);
        lost |= total(&machine) < 10;
        let machine = Machine::new();
        schedule::run(&machine, seed, Deaths::None, adders(5, true));
        assert_eq!(total(&machine), 10, "seed {seed}: a whole add is lost");
    }
    assert!(lost, "no seed put one process between another's load and store");
}

/// The same seed gives the same run.
#[test]
fn a_run_is_made_again_from_its_seed() {
    for seed in 0..16 {
        let traced = |seed| {
            let machine = Machine::new();
            let outcome = schedule::run(&machine, seed, Deaths::OneIn { one_in: 7, most: 1 }, adders(6, false));
            (outcome.trace, outcome.ended, total(&machine))
        };
        assert_eq!(traced(seed), traced(seed), "seed {seed}");
    }
}

/// A process told to die at a call does: nothing of it runs from that call on, and the other goes on.
#[test]
fn a_process_dies_at_any_call_and_nothing_of_it_runs_after() {
    // A process of five adders makes six calls: the memory, then five adds.
    for call in 0..6 {
        let machine = Machine::new();
        let outcome = schedule::run(&machine, 3, Deaths::At { nth: 0, call }, adders(5, true));
        let ended: Vec<Ended> = outcome.ended.values().copied().collect();
        assert_eq!(ended[0], Ended::Died(call), "it died at call {call}");
        assert_eq!(ended[1], Ended::Finished);
        // Its first call makes the memory, and each after is one whole add: so many are done, and no more.
        let done = call.saturating_sub(1);
        assert_eq!(total(&machine), 5 + done, "call {call}");
    }
    // Told to die at a call it never makes, it finishes.
    let machine = Machine::new();
    let outcome = schedule::run(&machine, 3, Deaths::At { nth: 0, call: 6 }, adders(5, true));
    assert!(outcome.ended.values().all(|ended| *ended == Ended::Finished));
}

/// A process that dies in a write of several sectors leaves some of them written and not the rest, in what
/// every process reads and not only on the medium.
#[test]
fn a_death_inside_a_write_tears_it_where_the_process_left_it() {
    let mut torn = false;
    for seed in 0..200 {
        let machine = Machine::new();
        let writer: Part = Box::new(|process: &mut Process| {
            let mut data = process.data().expect("made");
            data.grow(4 * 512).expect("grown");
            let _ = data.write(0, &[9; 4 * 512]);
        });
        let outcome = schedule::run(&machine, seed, Deaths::OneIn { one_in: 3, most: 1 }, vec![writer]);
        let Some(bytes) = machine.bytes(Name::Data) else { continue };
        if bytes.len() < 4 * 512 || !matches!(outcome.ended.values().next(), Some(Ended::Died(_))) {
            continue;
        }
        let written: Vec<bool> = bytes.chunks(512).map(|sector| sector[0] == 9).collect();
        // Written sectors come first: a write is taken from its start.
        assert!(written.windows(2).all(|pair| pair[0] || !pair[1]), "seed {seed}: {written:?}");
        torn |= written.contains(&true) && written.contains(&false);
    }
    assert!(torn, "no death tore a write");
}

/// So does one that begins inside a sector: with none of its sectors taken nothing of it is written, and what is
/// before it in its first sector is as it was.
#[test]
fn a_death_inside_a_write_that_begins_inside_a_sector_tears_it_the_same() {
    let (mut none, mut some) = (0, 0);
    for seed in 0..300 {
        let machine = Machine::new();
        let writer: Part = Box::new(|process: &mut Process| {
            let mut data = process.data().expect("made");
            data.grow(4 * 512).expect("grown");
            let _ = data.write(100, &[9; 3 * 512]);
        });
        let outcome = schedule::run(&machine, seed, Deaths::OneIn { one_in: 3, most: 1 }, vec![writer]);
        let Some(bytes) = machine.bytes(Name::Data) else { continue };
        assert_eq!(outcome.finding, None, "seed {seed}");
        if bytes.len() < 4 * 512 || !matches!(outcome.ended.values().next(), Some(Ended::Died(_))) {
            continue;
        }
        assert!(bytes[..100].iter().all(|byte| *byte == 0), "seed {seed}");
        let written = bytes[100..].iter().take_while(|byte| **byte == 9).count();
        assert!(bytes[100 + written..].iter().all(|byte| *byte == 0), "seed {seed}");
        assert!(written == 0 || written == 3 * 512 || (100 + written).is_multiple_of(512), "seed {seed}: {written}");
        none += usize::from(written == 0);
        some += usize::from(written > 0 && written < 3 * 512);
    }
    assert!(none > 0 && some > 0, "{none} with nothing written, {some} torn");
}

/// Two processes that each hold one lock and wait for the other's never wake: the run says so and ends.
#[test]
fn processes_that_wait_for_each_other_are_found() {
    let crossed = |first: Lock, second: Lock| -> Part {
        Box::new(move |process: &mut Process| {
            assert_eq!(process.lock(first, How::Exclusive, true), Ok(true));
            let _ = process.lock(second, How::Exclusive, true);
        })
    };
    let (mut found, mut both) = (false, false);
    for seed in 0..32 {
        let machine = Machine::new();
        let outcome = schedule::run(
            &machine,
            seed,
            Deaths::None,
            vec![crossed(Lock::Writer, Lock::Recovery), crossed(Lock::Recovery, Lock::Writer)],
        );
        if let Some(finding) = &outcome.finding {
            // Either both hold one and wait for the other's, or one took both and ended holding them.
            assert!(finding.contains("nothing that runs could wake them"), "{finding}");
            let asleep = outcome.ended.values().filter(|ended| **ended == Ended::Asleep).count();
            assert!(asleep >= 1, "seed {seed}: {:?}", outcome.ended);
            found = true;
            both |= asleep == 2;
        } else {
            panic!("seed {seed}: neither lets go, so one must be left waiting");
        }
    }
    assert!(found && both, "no seed crossed the locks");
}

/// A lock waited for is given once it is let go, and a dead process's lock once the system lets it go: every
/// process that waits gets it, and does what it holds it for alone.
#[test]
fn a_lock_that_is_waited_for_is_given_and_held_alone() {
    // `alone` checks that no other is inside while it is: true unless one may die inside and leave its mark.
    let holder = |alone: bool| -> Part {
        Box::new(move |process: &mut Process| {
            let words = process.shared(2).expect("made");
            for _ in 0..3 {
                assert_eq!(process.lock(Lock::Writer, How::Exclusive, true), Ok(true));
                let inside = words.add(1, 1);
                assert!(!alone || inside == 0, "another holds it");
                words.store(0, words.load(0) + 1);
                let _ = words.add(1, u64::MAX);
                process.unlock(Lock::Writer).expect("let go");
            }
        })
    };
    for seed in 0..48 {
        let machine = Machine::new();
        let outcome = schedule::run(&machine, seed, Deaths::None, vec![holder(true), holder(true), holder(true)]);
        assert!(outcome.finding.is_none(), "seed {seed}: {:?}", outcome.finding);
        assert_eq!(total_of(&machine, 2), 9, "seed {seed}");
    }
    // One dies holding it; the system lets it go in time and the others finish.
    let mut died_holding = false;
    for seed in 0..48 {
        let machine = Machine::new();
        let outcome = schedule::run(
            &machine,
            seed,
            Deaths::OneIn { one_in: 6, most: 1 },
            vec![holder(false), holder(false), holder(false)],
        );
        assert!(outcome.finding.is_none(), "seed {seed}: {:?}", outcome.finding);
        let finished = outcome.ended.values().filter(|ended| **ended == Ended::Finished).count();
        let died = outcome.ended.values().filter(|ended| matches!(ended, Ended::Died(_))).count();
        assert_eq!(finished + died, 3, "seed {seed}: {:?}", outcome.ended);
        died_holding |= died == 1 && !total_of(&machine, 2).is_multiple_of(3);
    }
    assert!(died_holding, "no process died part-way through what it held the lock for");
}

/// The system lets go of a dead process's lock at some turn while others run, not only once all else sleeps: a
/// process that only tries the lock, and never sleeps, is given it in time.
#[test]
fn a_dead_processs_lock_is_let_go_while_others_run() {
    let mut given = false;
    for seed in 0..32 {
        let machine = Machine::new();
        // The first holds its own lock and says so, then dies at its next call.
        let first: Part = Box::new(|process: &mut Process| {
            assert_eq!(process.lock(Lock::Own, How::Exclusive, false), Ok(true));
            process.shared(1).expect("made").store(0, 1);
            let _ = process.data();
        });
        let asker: Part = Box::new(|process: &mut Process| {
            let words = process.shared(1).expect("made");
            while words.load(0) == 0 {
                process.wait(0, 0, u64::MAX).expect("waited");
            }
            let other = process.others().expect("listed")[0];
            for _ in 0..60 {
                if process.lock(Lock::Of(other), How::Shared, false) == Ok(true) {
                    process.forget(other).expect("forgotten");
                    return;
                }
            }
        });
        let outcome = schedule::run(&machine, seed, Deaths::At { nth: 0, call: 3 }, vec![first, asker]);
        given |= !machine.names().iter().any(|name| matches!(name, Name::Own(1)));
        assert!(outcome.finding.is_none(), "seed {seed}: {:?}", outcome.finding);
    }
    assert!(given, "no dead process's lock was let go while another tried it");
}

/// A wait ends once its word changes; the waiter is not run until then, but may be woken for nothing.
#[test]
fn a_wait_ends_once_its_word_changes() {
    for seed in 0..32 {
        let machine = Machine::new();
        let waiter: Part = Box::new(|process: &mut Process| {
            let words = process.shared(1).expect("made");
            while words.load(0) == 0 {
                process.wait(0, 0, u64::MAX).expect("waited");
            }
        });
        let setter: Part = Box::new(|process: &mut Process| {
            let words = process.shared(1).expect("made");
            words.store(0, 1);
            process.wake(0).expect("woken");
        });
        let outcome: Outcome = schedule::run(&machine, seed, Deaths::None, vec![waiter, setter]);
        assert!(outcome.finding.is_none(), "seed {seed}: {:?}", outcome.finding);
        assert!(outcome.ended.values().all(|ended| *ended == Ended::Finished));
    }
}

/// A check that fails inside a process fails the check that ran the schedule, with the process, what it said and
/// the seed named: nothing that reads the outcome, or does not, lets a failed check pass.
#[test]
fn a_check_that_fails_in_a_process_fails_the_run() {
    let machine = Machine::new();
    let failing: Part = Box::new(|process: &mut Process| {
        let words = process.shared(1).expect("made");
        let _ = words.load(0);
        panic!("the check in the process failed");
    });
    let mut parts = adders(5, true);
    parts.push(failing);
    let ran =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| schedule::run(&machine, 7, Deaths::None, parts)));
    let said = ran.expect_err("the run panics");
    let said = said.downcast_ref::<String>().expect("a message");
    assert!(
        said.contains("seed 0x7") && said.contains("panicked") && said.contains("the check in the process failed"),
        "{said}"
    );
}

/// A check that fails inside a process ends the run there: a process waiting for what only the failed one would
/// have done is unwound at its next call, and does not wait on until a runner's limit. The waiting is bounded here
/// so that a schedule which let it go on ends too, at the bound, and is told by it.
#[test]
fn a_check_that_fails_in_a_process_ends_the_run_there() {
    const BOUND: u64 = 10_000;
    const { assert!(BOUND < schedule::TURNS / 4) };
    for seed in 0..20 {
        let machine = Machine::new();
        let failing: Part = Box::new(|process: &mut Process| {
            let words = process.shared(1).expect("made");
            let _ = words.load(0);
            panic!("the check in the process failed");
        });
        let waited = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let counted = std::sync::Arc::clone(&waited);
        let waiting: Part = Box::new(move |process: &mut Process| {
            let words = process.shared(1).expect("made");
            for _ in 0..BOUND {
                if words.load(0) != 0 {
                    return;
                }
                counted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        });
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            schedule::run(&machine, seed, Deaths::None, vec![waiting, failing])
        }));
        let said = ran.expect_err("the run panics");
        let said = said.downcast_ref::<String>().expect("a message");
        assert!(said.contains("panicked: the check in the process failed"), "{said}");
        let waited = waited.load(std::sync::atomic::Ordering::Relaxed);
        assert!(waited < BOUND, "seed {seed}: the waiting process went on to its bound after the check failed");
    }
}

/// A run that goes on with nothing panicked ends at the schedule's bound, naming each process that lives and what
/// it is doing, and not at a runner's limit.
#[test]
fn a_run_that_goes_on_ends_at_its_bound() {
    let machine = Machine::new();
    let spinning: Part = Box::new(|process: &mut Process| {
        let words = process.shared(1).expect("made");
        // Bounded past the schedule's own, so that a schedule with no bound ends here and is told by it.
        for _ in 0..2 * schedule::TURNS {
            if words.load(0) != 0 {
                return;
            }
        }
    });
    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        schedule::run(&machine, 3, Deaths::None, vec![spinning])
    }));
    let said = ran.expect_err("the run panics");
    let said = said.downcast_ref::<String>().expect("a message");
    assert!(said.contains("seed 0x3") && said.contains(&format!("passed {} turns", schedule::TURNS)), "{said}");
    assert!(said.contains("Ready at call"), "it says what the process was doing: {said}");
}

/// A process that dies holding a lock, and another that tries it, sleeping between tries on a word nobody wakes for
/// as long as its bound: in some order a seed draws, the system lets the lock go after a try is refused and before the
/// sleep, so that nothing wakes the sleeper but its bound. After a death the clock comes to it, and the sleeper takes
/// the lock. Before, such a run ended as a finding, every process asleep (#341's check, seed 397, and the kernel's
/// sync lock's tries, which sleep so for a holder that died).
#[test]
fn a_sleep_after_a_death_ends_by_its_bound() {
    let mut by_the_bound = 0;
    for seed in 0..200 {
        let machine = Machine::new();
        let holder: Part = Box::new(|process: &mut Process| {
            if process.lock(Lock::Writer, How::Exclusive, false) == Ok(true) {
                // It dies at its next call, holding the lock.
                let _ = process.data();
            }
        });
        let trier: Part = Box::new(|process: &mut Process| {
            let words = process.shared(1).expect("made");
            for _ in 0..1_000 {
                if process.lock(Lock::Writer, How::Exclusive, false) == Ok(true) {
                    return;
                }
                process.wait(0, words.load(0), 100).expect("waited");
            }
            panic!("the lock was never given");
        });
        let outcome = schedule::run(&machine, seed, Deaths::At { nth: 0, call: 1 }, vec![holder, trier]);
        assert!(outcome.finding.is_none(), "seed {seed}: {:?}", outcome.finding);
        assert!(!outcome.ended.values().any(|ended| *ended == Ended::Asleep), "seed {seed}: {:?}", outcome.ended);
        by_the_bound += outcome.bounds;
    }
    assert!(by_the_bound > 0, "no seed let the lock go between a refused try and the sleep");
    eprintln!("schedule: {by_the_bound} sleeps after a death ended by their bound, of 200 seeds");
}

/// With no death, a process asleep with nothing to wake it but its wait's bound is a wake lost, and found, unless the
/// clock happens to move past the bound first, as it does now and then: the bound is never sought.
#[test]
fn a_sleep_only_its_bound_would_end_is_found_where_nobody_died() {
    let mut found = 0;
    for seed in 0..64 {
        let machine = Machine::new();
        let sleeper: Part = Box::new(|process: &mut Process| {
            let words = process.shared(1).expect("made");
            process.wait(0, words.load(0), 100).expect("waited");
        });
        let outcome = schedule::run(&machine, seed, Deaths::None, vec![sleeper]);
        assert_eq!(outcome.bounds, 0, "seed {seed}: the clock was brought to a bound with nobody dead");
        if let Some(finding) = &outcome.finding {
            assert!(finding.contains("nothing that runs could wake them"), "{finding}");
            found += 1;
        }
    }
    assert!(found > 32, "the sleep was found in only {found} of 64 seeds");
}
