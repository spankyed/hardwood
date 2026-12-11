//! Which of the journal's checkpoint records a recovery starts from: one that was never published hides none that was
//! and is not believed, and one that did not verify is not kept as the one before.

use crate::between;
use crate::chain;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use hardwood_format::journal::Kind;
use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Error, Hold};
use hardwood_kernel::journal::{Journal, LEAST};
use hardwood_kernel::system::{File, How, Lock, System};
use hardwood_kernel::tree::{At, Db};
use hardwood_sim::Syncing;
use hardwood_sim::machine::{Machine, Name, Process};
use hardwood_sim::schedule::{self, Deaths, Ended, Part};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;

thread_local! {
    /// How many times another process ran between a process's calls, in the test this thread runs.
    static RAN: Cell<usize> = const { Cell::new(0) };
}

/// Whether neither the writer lock nor the sync lock is held: another process run between a process's calls runs
/// only then, since what it would wait for the paused one to let go of, nothing would. Each time it is, it is counted.
fn free(other: &mut Hold<Process>) -> bool {
    let free = [Lock::Writer, Lock::Sync].into_iter().all(|which| {
        let taken = other.system().lock(which, How::Exclusive, false).expect("it is asked");
        if taken {
            other.system().unlock(which).expect("it is let go");
        }
        taken
    });
    if free {
        RAN.set(RAN.get() + 1);
    }
    free
}

/// That another process ran between calls in the test this thread runs, said and asserted: that a lock was held at
/// every call would leave the test asking nothing, unseen.
fn ran_between(test: &str) {
    let ran = RAN.take();
    eprintln!("hidden: {test}: another process ran between calls {ran} times");
    assert!(ran > 0, "{test}: another process ran at no call");
}

fn put(hold: &mut Hold<Process>, n: u8, with: u8) -> Seq {
    hold.transact(|db| db.put(b"t", &[n], &[with; 900]).map(|_| ())).expect("it is committed").0
}

fn closed(machine: &Machine, mut hold: Hold<Process>) {
    let me = hold.system().me();
    drop(hold);
    machine.kill(me);
    for (lock, of) in machine.held_by_the_dead() {
        machine.let_go(lock, of);
    }
}

#[test]
fn a_checkpoint_never_published_hides_none_where_the_newest_published_does_not_verify() {
    let (mut opened, mut refused) = (0, 0);
    for reads in [false, true] {
        for after in [1, 5, 20, 60] {
            let machine = Machine::new();
            machine.sync_as(Syncing::AsLinux);
            let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
            hold.set_lease(u64::MAX / 2);
            let mut other = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
            for n in 0..40 {
                put(&mut hold, n, 1);
            }
            // What these free a later commit may be given, unless a reader holds it.
            let reader = if reads { Some(other.read().expect("it begins")) } else { None };
            for n in 0..40 {
                put(&mut hold, n, 2);
            }
            hold.checkpoint().expect("a checkpoint");
            for n in 0..10 {
                put(&mut hold, n, 3);
            }
            hold.checkpoint().expect("a checkpoint");
            let (root, _) = hold.lock_file().root().expect("a root");
            for n in 10..30 {
                put(&mut hold, n, 4);
            }
            hold.sync().expect("it is synced");
            let segment = hold.journal().tail().segment;
            machine.refuse_next_sync(Name::Segment(segment));
            assert_eq!(hold.checkpoint(), Err(Error::Poisoned));
            drop(reader);
            hold.recover().expect("it recovers");
            for n in 0..after {
                put(&mut hold, n % 40, 5);
            }
            hold.sync().expect("it is synced");
            let wanted: Vec<_> =
                (0..40).map(|n| hold.tree().get(At::Newest, b"t", &[n]).expect("it is read")).collect();
            drop(other);
            closed(&machine, hold);
            machine.restart(1);
            // The newest checkpoint that was published: its sync lied.
            let mut lies = machine.process();
            let mut data = lies.data().expect("there is data");
            data.write(root.get() * u64::from(PAGE) + 64, &[0x5A; 32]).expect("it is written");
            data.sync().expect("it is synced");
            machine.kill(lies.me());
            match Hold::open(machine.process(), WHICH, LEAST) {
                Ok(mut again) => {
                    opened += 1;
                    let found: Vec<_> =
                        (0..40).map(|n| again.tree().get(At::Newest, b"t", &[n]).expect("it is read")).collect();
                    assert!(found == wanted, "reads {reads}, {after} after: not what was durable");
                }
                Err(failed) => {
                    refused += 1;
                    eprintln!("reads {reads}, {after} after: {failed:?}");
                }
            }
        }
    }
    assert_eq!(refused, 0, "{opened} opened");
}

/// Two checkpoints refused their records' syncs, one after another, and nothing else wrong.
#[test]
fn checkpoints_never_published_hide_none_that_were() {
    let (mut opened, mut refused, mut damaged) = (0, 0, 0);
    for tries in [1, 2, 3] {
        for after in [1, 5, 20, 60] {
            for between in [1, 10, 30] {
                let at = format!("{tries} tries, {after} after, {between} between");
                let machine = Machine::new();
                machine.sync_as(Syncing::AsLinux);
                let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
                hold.set_lease(u64::MAX / 2);
                for n in 0..40 {
                    put(&mut hold, n, 1);
                }
                for n in 0..40 {
                    put(&mut hold, n, 2);
                }
                hold.checkpoint().expect("a checkpoint");
                for n in 0..10 {
                    put(&mut hold, n, 3);
                }
                hold.checkpoint().expect("a checkpoint");
                for t in 0..tries {
                    let mut other = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
                    let reader = other.read().expect("it begins");
                    for n in 0..between {
                        put(&mut hold, n, 4 + t);
                    }
                    hold.sync().expect("it is synced");
                    let segment = hold.journal().tail().segment;
                    machine.refuse_next_sync(Name::Segment(segment));
                    assert_eq!(hold.checkpoint(), Err(Error::Poisoned));
                    drop(reader);
                    drop(other);
                    hold.recover().expect("it recovers");
                }
                for n in 0..after {
                    put(&mut hold, n % 40, 9);
                }
                hold.sync().expect("it is synced");
                let wanted: Vec<_> =
                    (0..40).map(|n| hold.tree().get(At::Newest, b"t", &[n]).expect("it is read")).collect();
                closed(&machine, hold);
                machine.restart(1);
                match Hold::open(machine.process(), WHICH, LEAST) {
                    Ok(mut again) => {
                        opened += 1;
                        let found: Result<Vec<_>, _> =
                            (0..40).map(|n| again.tree().get(At::Newest, b"t", &[n])).collect();
                        if found.as_ref() != Ok(&wanted) {
                            damaged += 1;
                            eprintln!(
                                "{at}: opened to {}",
                                found.map(|_| "other rows".to_string()).unwrap_or_else(|e| format!("{e:?}"))
                            );
                        }
                    }
                    Err(failed) => {
                        refused += 1;
                        eprintln!("{at}: {failed:?}");
                    }
                }
            }
        }
    }
    assert_eq!((refused, damaged), (0, 0), "{opened} opened");
}

/// A process takes a checkpoint, and between two of its calls another's sync fails and it recovers the session. What the
/// expired one does from there publishes no checkpoint: nothing has held its pages since.
#[test]
fn a_process_a_recovery_expired_publishes_no_checkpoint() {
    let (mut expired, mut whole, mut after) = (0, 0, 0);
    for call in 0.. {
        let machine = Machine::new();
        machine.sync_as(Syncing::AsLinux);
        let process = between::process(&machine);
        let me = process.me();
        let mut hold = Hold::make(process, PAGE, WHICH, LEAST, 1).expect("it is made");
        for n in 0..40 {
            put(&mut hold, n, 1);
        }
        hold.checkpoint().expect("a checkpoint");
        for n in 0..20 {
            put(&mut hold, n, 2);
        }
        let other = Rc::new(RefCell::new(Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins")));
        let stood: Rc<RefCell<Option<(Seq, Seq)>>> = Rc::default();
        let (by, noted, on) = (Rc::clone(&other), Rc::clone(&stood), machine.clone());
        let mut answered = None;
        let more = between::between(
            me,
            call,
            move || {
                let mut by = by.borrow_mut();
                if !free(&mut by) {
                    return;
                }
                let segment = by.journal().tail().segment;
                on.refuse_next_sync(Name::Segment(segment));
                if by.transact(|db| db.put(b"t", &[50], b"more").map(|_| ())).is_err() || by.sync().is_ok() {
                    return;
                }
                by.recover().expect("it recovers");
                *noted.borrow_mut() = Some(by.lock_file().checkpoints());
            },
            || answered = Some(hold.checkpoint()),
        );
        if let Some(stood) = *stood.borrow() {
            // A recovery made at a call after the checkpoint was published, the wake as its writer lock is let go,
            // found it published: it was not the expired one's.
            match answered {
                Some(Ok(Some(seq))) => {
                    assert_eq!(stood.0, seq, "call {call}: published after the recovery");
                    after += 1;
                }
                _ => {
                    assert!(
                        matches!(answered, Some(Err(Error::Expired | Error::Poisoned))),
                        "call {call}: {answered:?}"
                    );
                    expired += 1;
                }
            }
            let now = other.borrow().lock_file().checkpoints();
            assert_eq!(now, stood, "call {call}: answered {answered:?}");
        }
        whole += u32::from(matches!(answered, Some(Ok(Some(_)))));
        if !more {
            break;
        }
    }
    assert!(expired > 10 && whole > 0, "{expired} expired, {whole} whole");
    eprintln!("hidden: {expired} checkpoints expired by a recovery, {after} recovered after it was published");
    ran_between("a_process_a_recovery_expired_publishes_no_checkpoint");
}

/// The journal's records that are no commit's: each checkpoint's commit, and what each epoch stands on.
fn marks(machine: &Machine) -> Vec<(bool, Seq)> {
    let mut process = machine.process();
    let mut journal = Journal::open(&mut process, WHICH, LEAST).expect("it is found");
    let mut reading = journal.read();
    let mut marks = Vec::new();
    while let Some((_, record)) = reading.next(&mut process).expect("it is read") {
        match record.kind {
            Kind::Checkpoint { seq, .. } => marks.push((true, seq)),
            Kind::Epoch { stands_on, .. } => marks.push((false, stands_on)),
            _ => {}
        }
    }
    marks
}

fn wanted(hold: &mut Hold<Process>) -> Vec<Option<Vec<u8>>> {
    hold.catch_up().expect("it follows");
    (0..80).map(|n| hold.tree().get(At::Newest, b"t", &[n]).expect("it is read")).collect()
}

/// The root of the newest commit, written over on the medium: the checkpoint of it does not verify.
fn lied(machine: &Machine, root: u64) {
    let mut process = machine.process();
    let mut data = process.data().expect("there is data");
    data.write(root * u64::from(PAGE) + 64, &[0x5A; 32]).expect("it is written");
    data.sync().expect("it is synced");
    machine.kill(process.me());
}

fn root(hold: &Hold<Process>) -> u64 {
    hold.lock_file().root().expect("a root").0.get()
}

/// A checkpoint one of whose process's calls is its last, its record appended and not published: a record that counts,
/// and whose pages nothing holds once another is the first published.
fn dies_checkpointing(machine: &Machine, hold: &Hold<Process>) {
    let tail = |hold: &Hold<Process>| hold.lock_file().words(hold.lock_file().state().in_use).tail;
    let before = tail(hold);
    // Each that dies is one more whose slots the next looks at, so its calls are gone through faster than that: if
    // a death cost the next more than the step, it would never reach its record, and that is a failure, not a wait.
    // The most rounds any of this file's tests takes is 41. The bound is of rounds and not of time: a round costs
    // more the more have died, since the simulation looks at every dead process at each turn and a look reads every
    // slot, so a run that never reaches its record ends at the bound only after hours.
    const ROUNDS: u64 = 256;
    for round in 0..ROUNDS {
        let call = 7 * round;
        let part: Part = Box::new(|process: &mut Process| {
            let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
            hold.checkpoint().expect("a checkpoint");
        });
        let newest = hold.lock_file().checkpoints().0;
        let outcome = schedule::run(machine, 1, Deaths::At { nth: 0, call }, vec![part]);
        for (lock, process) in machine.held_by_the_dead() {
            machine.let_go(lock, process);
        }
        assert!(matches!(outcome.ended.values().next(), Some(Ended::Died(_))), "call {call}: it went on");
        assert_eq!(hold.lock_file().checkpoints().0, newest, "call {call}: it was published");
        // Its record is there for good once the tail is past it.
        if tail(hold) != before {
            return;
        }
    }
    panic!("no checkpointer reached its record in {ROUNDS} rounds: each death costs the next more than the step");
}

/// Checkpointers die between their records and publishing them, and what they hold is written over; the first that is
/// published lied. Neither of the others is believed for what is left of it, and the journal is whole.
#[test]
fn records_never_published_are_passed_over_and_the_empty_database_is_reached() {
    for deaths in [1, 2, 3] {
        let machine = Machine::new();
        let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        for n in 0..80 {
            put(&mut hold, n, 1);
        }
        for n in 0..deaths {
            for at in 0..3 {
                put(&mut hold, n * 3 + at, 2);
            }
            hold.sync().expect("it is synced");
            dies_checkpointing(&machine, &hold);
        }
        hold.catch_up().expect("it follows");
        for n in 0..80 {
            put(&mut hold, n, 3);
        }
        let newest = hold.checkpoint().expect("a checkpoint").expect("there is something newer");
        assert_eq!(hold.lock_file().checkpoints(), (newest, Seq::NONE));
        // What the published one does not hold is given out: the pages of every one before it.
        let at = root(&hold);
        for round in 0..3 {
            for n in 0..80 {
                put(&mut hold, n, 4 + round);
            }
        }
        hold.sync().expect("it is synced");
        let rows = wanted(&mut hold);
        closed(&machine, hold);
        machine.restart(u64::from(deaths));
        lied(&machine, at);
        let mut again = Hold::open(machine.process(), WHICH, LEAST).expect("the journal is whole");
        assert!(wanted(&mut again) == rows, "{deaths} died: not what was durable");
        assert_eq!(again.lock_file().checkpoints(), (Seq::NONE, Seq::NONE));
    }
}

/// An open falls back from a checkpoint that lied. What its session stands on is before its first checkpoint, whatever it
/// does first; and where that checkpoint lies in its turn, what was fallen back to is there.
#[test]
fn a_checkpoint_that_lied_is_passed_over_for_good_and_the_next_to_lie_is_covered() {
    for commits in [0, 1, 40] {
        let machine = Machine::new();
        let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        for n in 0..80 {
            put(&mut hold, n, 1);
        }
        let stands_on = hold.checkpoint().expect("a checkpoint").expect("there is something newer");
        for n in 0..40 {
            put(&mut hold, n, 2);
        }
        let second = hold.checkpoint().expect("a checkpoint").expect("there is something newer");
        let at = root(&hold);
        closed(&machine, hold);
        machine.restart(0);
        lied(&machine, at);
        let mut hold = Hold::open(machine.process(), WHICH, LEAST).expect("it falls back");
        for n in 0..commits {
            put(&mut hold, n, 3);
        }
        let third = hold.checkpoint().expect("a checkpoint").expect("there is something newer");
        assert_eq!(hold.lock_file().checkpoints(), (third, stands_on));
        let marks = marks(&machine);
        let of = |mark| marks.iter().rposition(|held| *held == mark);
        assert_eq!(third == second, commits == 0, "taken again of the same commit where there is no other");
        // The first write's epoch record is of what was fallen back to.
        assert_eq!(of((true, second)) < of((false, stands_on)), commits > 0, "{marks:?}");
        let at = root(&hold);
        for round in 0..3 {
            for n in 0..80 {
                put(&mut hold, n, 5 + round);
            }
        }
        hold.sync().expect("it is synced");
        let rows = wanted(&mut hold);
        closed(&machine, hold);
        machine.restart(1);
        lied(&machine, at);
        let mut again = Hold::open(machine.process(), WHICH, LEAST).expect("it falls back again");
        assert_eq!(again.lock_file().checkpoints(), (stands_on, Seq::NONE));
        assert!(wanted(&mut again) == rows, "{commits} commits: not what was durable");
    }
}

/// An epoch begun between any two calls of a checkpoint: what is published is one by every epoch record in the journal.
#[test]
fn a_checkpoint_an_epoch_was_begun_across_is_not_published() {
    let (mut refused, mut published) = (0, 0);
    for call in 0.. {
        let machine = Machine::new();
        let process = between::process(&machine);
        let me = process.me();
        let mut hold = Hold::make(process, PAGE, WHICH, LEAST, 1).expect("it is made");
        for n in 0..20 {
            put(&mut hold, n, 1);
        }
        let mut other = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
        let mut answered = None;
        let more = between::between(
            me,
            call,
            move || {
                if !free(&mut other) {
                    return;
                }
                let ended = other.lock_file().committed();
                other.begin_epoch(2, Some((ended.epoch(), ended.place()))).expect("it is begun");
            },
            || answered = Some(hold.checkpoint().expect("no sync failed")),
        );
        let newest = hold.lock_file().checkpoints().0;
        let marks = marks(&machine);
        if newest != Seq::NONE {
            published += 1;
            let at = marks.iter().position(|mark| *mark == (true, newest)).expect("its record is there");
            assert!(marks[at..].iter().all(|(of, seq)| *of || *seq >= newest), "call {call}: {marks:?}");
        } else {
            assert_eq!(answered, Some(None), "call {call}");
            refused += 1;
        }
        if !more {
            break;
        }
    }
    assert!(refused > 0 && published > 0, "{refused} refused, {published} published");
    ran_between("a_checkpoint_an_epoch_was_begun_across_is_not_published");
}

/// A checkpoint whose record was refused its sync has its pages written over, all but what was stamped since the one
/// before it: it is not taken by an open after the recovery, nor looked at.
#[test]
fn a_checkpoint_a_recovery_passed_over_is_not_tried() {
    let machine = Machine::new();
    machine.sync_as(Syncing::AsLinux);
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    for n in 0..80 {
        put(&mut hold, n, 1);
    }
    let stands_on = hold.checkpoint().expect("a checkpoint").expect("there is something newer");
    for n in 0..10 {
        put(&mut hold, n, 2);
    }
    hold.sync().expect("it is synced");
    let passed_over = hold.lock_file().committed();
    machine.refuse_next_sync(Name::Segment(hold.journal().tail().segment));
    assert_eq!(hold.checkpoint(), Err(Error::Poisoned));
    hold.recover().expect("it recovers");
    assert_eq!(hold.lock_file().checkpoints(), (stands_on, Seq::NONE));
    let marks = marks(&machine);
    let at = marks.iter().position(|mark| *mark == (true, passed_over)).expect("its record is there");
    assert_eq!(marks[at + 1..], [(false, stands_on)]);
    closed(&machine, hold);
    let opened = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
    assert_eq!(opened.lock_file().checkpoints(), (stands_on, Seq::NONE), "its pages are as they were, and it is none");
}

/// The pages a commit's words name: its catalog's root, and the chain that says its space.
fn named(machine: &Machine, hold: &Hold<Process>) -> Vec<u64> {
    let words = hold.lock_file().words(hold.lock_file().state().in_use);
    let file = machine.bytes(Name::Data).expect("it is there");
    let space = words.space.map(|space| chain::pages(&file, space, u64::from(PAGE)));
    space.into_iter().flatten().map(|(page, _)| page).chain([root(hold)]).collect()
}

/// Every page of the data file written over that is the same in two copies of it, and not all zeros, but for some.
fn written_over_where_the_same(machine: &Machine, one: &[u8], other: &[u8], but: &[u64]) {
    let page = PAGE as usize;
    let mut process = machine.process();
    let mut data = process.data().expect("there is data");
    let mut pages = 0;
    for n in 1..one.len() / page {
        let held = &one[n * page..(n + 1) * page];
        let same = other.get(n * page..(n + 1) * page) == Some(held);
        if same && held.iter().any(|byte| *byte != 0) && !but.contains(&(n as u64)) {
            data.write(n as u64 * u64::from(PAGE) + 64, &[0x5A; 32]).expect("it is written");
            pages += 1;
        }
    }
    data.sync().expect("it is synced");
    machine.kill(process.me());
    assert!(pages > 0);
}

/// Two checkpointers die before they publish, and of what the second holds all that was stamped since the first is there
/// and nothing else. It is not believed, though as the newest that is all that would be read of it.
#[test]
fn one_never_published_is_not_believed_for_what_was_stamped_since_the_one_before() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let mut held = Vec::new();
    for n in 0..80 {
        put(&mut hold, n, 1);
    }
    for round in 0..2 {
        put(&mut hold, round, 2);
        hold.sync().expect("it is synced");
        dies_checkpointing(&machine, &hold);
        held.push(machine.bytes(Name::Data).expect("it is there"));
    }
    hold.catch_up().expect("it follows");
    put(&mut hold, 9, 3);
    let newest = hold.checkpoint().expect("a checkpoint").expect("there is something newer");
    assert_eq!(hold.lock_file().checkpoints(), (newest, Seq::NONE));
    let at = root(&hold);
    let rows = wanted(&mut hold);
    closed(&machine, hold);
    machine.restart(0);
    lied(&machine, at);
    written_over_where_the_same(&machine, &held[0], &held[1], &[]);
    let mut again = Hold::open(machine.process(), WHICH, LEAST).expect("the journal is whole");
    assert_eq!(again.lock_file().checkpoints(), (Seq::NONE, Seq::NONE));
    assert!(wanted(&mut again) == rows);
}

/// Of the newest, an open walks what was stamped since the one before it, and not the file: a page from before that is
/// not what it was is not met there. Of one fallen back to it walks all.
#[test]
fn an_open_walks_of_the_newest_what_was_stamped_since_the_one_before() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    for n in 0..80 {
        put(&mut hold, n, 1);
    }
    let previous = hold.checkpoint().expect("a checkpoint").expect("there is something newer");
    let (first, said) = (machine.bytes(Name::Data).expect("it is there"), named(&machine, &hold));
    put(&mut hold, 0, 2);
    let newest = hold.checkpoint().expect("a checkpoint").expect("there is something newer");
    let second = machine.bytes(Name::Data).expect("it is there");
    let (at, rows) = (root(&hold), wanted(&mut hold));
    closed(&machine, hold);
    machine.restart(0);
    written_over_where_the_same(&machine, &first, &second, &said);
    let again = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
    assert_eq!(again.lock_file().checkpoints(), (newest, previous));
    closed(&machine, again);
    // One that is fallen back to is walked whole, and is met there: the journal is whole, and is replayed from empty.
    machine.restart(0);
    lied(&machine, at);
    let mut again = Hold::open(machine.process(), WHICH, LEAST).expect("the journal is whole");
    assert_eq!(again.lock_file().checkpoints(), (Seq::NONE, Seq::NONE));
    assert!(wanted(&mut again) == rows);
}

/// Rows big enough that the journal goes on into another segment, and the one the database was made in is trimmed for
/// good once a checkpoint is past it.
fn past_the_first_segment(machine: &Machine, hold: &mut Hold<Process>) {
    let from = hold.journal().tail().segment;
    // A segment holds no more of these than its bytes over theirs: past that, the journal did not go on.
    let most = LEAST / (300 << 10) + 1;
    let mut puts = 0;
    while hold.journal().tail().segment == from {
        assert!(puts < most, "{puts} puts of 300 KiB and the journal is still in its segment");
        hold.transact(|db| db.put(b"big", b"k", &[7; 300 << 10]).map(|_| ())).expect("it is committed");
        puts += 1;
    }
    machine.process().sync_directory().expect("it is synced");
}

/// The newest is damaged, and so is one whose checkpointer died between the two that were published. The one before is
/// the third, is whole, and is taken: the journal is trimmed to it.
#[test]
fn the_third_that_counts_is_tried() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    for n in 0..80 {
        put(&mut hold, n, 1);
    }
    past_the_first_segment(&machine, &mut hold);
    let previous = hold.checkpoint().expect("a checkpoint").expect("there is something newer");
    put(&mut hold, 0, 2);
    hold.sync().expect("it is synced");
    let between = root(&hold);
    dies_checkpointing(&machine, &hold);
    hold.catch_up().expect("it follows");
    put(&mut hold, 1, 3);
    let newest = hold.checkpoint().expect("a checkpoint").expect("there is something newer");
    assert_eq!(hold.lock_file().checkpoints(), (newest, previous));
    assert!(!machine.names().contains(&Name::Segment(0)));
    let at = root(&hold);
    let rows = wanted(&mut hold);
    machine.process().sync_directory().expect("it is synced");
    closed(&machine, hold);
    machine.restart(0);
    lied(&machine, at);
    lied(&machine, between);
    let mut again = Hold::open(machine.process(), WHICH, LEAST).expect("it falls back to the third");
    assert_eq!(again.lock_file().checkpoints(), (previous, Seq::NONE));
    assert!(wanted(&mut again) == rows);
}

/// A checkpoint's record is there and its commit's is trimmed: it is none, whole as its pages are.
#[test]
fn a_checkpoint_whose_commit_is_trimmed_is_none() {
    let mut none = 0;
    for call in 0.. {
        let machine = Machine::new();
        let process = between::process(&machine);
        let me = process.me();
        let mut hold = Hold::make(process, PAGE, WHICH, LEAST, 1).expect("it is made");
        for n in 0..80 {
            put(&mut hold, n, 1);
        }
        let first = hold.lock_file().committed();
        // Between its commit and its record, the journal goes on into another segment.
        let mut other = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
        let on = machine.clone();
        let mut answered = None;
        let more = between::between(
            me,
            call,
            move || {
                if free(&mut other) {
                    past_the_first_segment(&on, &mut other);
                }
            },
            || answered = Some(hold.checkpoint().expect("no sync failed")),
        );
        if !more {
            break;
        }
        let mut roots = Vec::new();
        for n in 0..2 {
            put(&mut hold, n, 2);
            hold.checkpoint().expect("a checkpoint").expect("there is something newer");
            roots.push(root(&hold));
        }
        machine.process().sync_directory().expect("it is synced");
        if machine.names().contains(&Name::Segment(0)) || !marks(&machine).contains(&(true, first)) {
            continue;
        }
        assert_eq!(answered, Some(Some(first)), "call {call}");
        closed(&machine, hold);
        machine.restart(0);
        roots.into_iter().for_each(|at| lied(&machine, at));
        let opened = Hold::open(machine.process(), WHICH, LEAST).map(|_| ());
        assert_eq!(opened, Err(Error::NoCheckpoint), "call {call}");
        none += 1;
    }
    assert!(none > 3, "{none}");
    ran_between("a_checkpoint_whose_commit_is_trimmed_is_none");
}

/// What an open replays after the newest is laid out in what the one before it does not hold: both are whole after.
#[test]
fn a_replay_spares_the_checkpoint_before_the_newest() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    for round in 0..2 {
        for n in 0..80 {
            put(&mut hold, n, round);
        }
        hold.checkpoint().expect("a checkpoint");
    }
    let stands_on = hold.lock_file().checkpoints();
    for round in 2..4 {
        for n in 0..80 {
            put(&mut hold, n, round);
        }
    }
    hold.sync().expect("it is synced");
    closed(&machine, hold);
    let again = Hold::open(machine.process(), WHICH, LEAST).expect("it is replayed");
    assert_eq!(again.lock_file().checkpoints(), stands_on);
    let mut process = machine.process();
    let mut journal = Journal::open(&mut process, WHICH, LEAST).expect("it is found");
    let mut reading = journal.read();
    let mut whole = Vec::new();
    while let Some((_, record)) = reading.next(&mut process).expect("it is read") {
        if let Kind::Checkpoint { seq, root, space, .. } = record.kind {
            let mut tree = Db::open(process.data().expect("there is data")).expect("it opens");
            tree.follow(seq, root, space).expect("it is there");
            tree.verify(Seq::NONE).unwrap_or_else(|failed| panic!("{seq:?} of {stands_on:?}: {failed:?}"));
            whole.push(seq);
        }
    }
    assert_eq!(whole, [stands_on.1, stands_on.0]);
}

/// A checkpoint with nothing newer to be of appends nothing, and begins no epoch.
#[test]
fn a_checkpoint_of_nothing_newer_appends_nothing() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    put(&mut hold, 0, 1);
    hold.checkpoint().expect("a checkpoint").expect("there is something newer");
    closed(&machine, hold);
    let mut again = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
    let (before, tail) = (marks(&machine), again.lock_file().words(again.lock_file().state().in_use).tail);
    assert_eq!(again.checkpoint(), Ok(None));
    assert_eq!(marks(&machine), before);
    assert_eq!(again.lock_file().words(again.lock_file().state().in_use).tail, tail);
    assert!(again.lock_file().pending_epoch().is_some());
}

/// A newer checkpoint is published between two calls of one: the older is not published over it.
#[test]
fn a_checkpoint_a_newer_is_published_across_is_not_published() {
    let (mut newer, mut own) = (0, 0);
    for call in 0.. {
        let machine = Machine::new();
        let process = between::process(&machine);
        let me = process.me();
        let mut hold = Hold::make(process, PAGE, WHICH, LEAST, 1).expect("it is made");
        for n in 0..10 {
            put(&mut hold, n, 1);
        }
        let mut other = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
        let published: Rc<RefCell<Option<(Seq, Seq)>>> = Rc::default();
        let noted = Rc::clone(&published);
        let more = between::between(
            me,
            call,
            move || {
                if !free(&mut other) {
                    return;
                }
                put(&mut other, 20, 2);
                other.checkpoint().expect("a checkpoint").expect("there is something newer");
                *noted.borrow_mut() = Some(other.lock_file().checkpoints());
            },
            || {
                hold.checkpoint().expect("no sync failed");
            },
        );
        let now = hold.lock_file().checkpoints();
        match *published.borrow() {
            Some(published) if published.0 > now.0 => panic!("call {call}: {now:?} over {published:?}"),
            Some(published) => {
                assert_eq!(now, published, "call {call}");
                newer += 1;
            }
            None => own += 1,
        }
        if !more {
            break;
        }
    }
    assert!(newer > 10 && own > 0, "{newer} newer, {own} its own");
    ran_between("a_checkpoint_a_newer_is_published_across_is_not_published");
}

/// The first checkpoint there is, with commits made between any two of its calls, and with another's that notes a newer
/// commit and dies before them: its pages are its own as it is published, and it is whole.
#[test]
fn the_first_checkpoint_s_pages_are_held_as_it_is_taken() {
    for another in [false, true] {
        let mut across = 0;
        for call in 0.. {
            let machine = Machine::new();
            let process = between::process(&machine);
            let me = process.me();
            let mut hold = Hold::make(process, PAGE, WHICH, LEAST, 1).expect("it is made");
            for n in 0..80 {
                put(&mut hold, n, 1);
            }
            let of = hold.lock_file().committed();
            let mut other = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
            let committed = Rc::new(RefCell::new(false));
            let (noted, on) = (Rc::clone(&committed), machine.clone());
            let mut answered = None;
            let more = between::between(
                me,
                call,
                move || {
                    if !free(&mut other) {
                        return;
                    }
                    if another {
                        put(&mut other, 0, 2);
                        other.sync().expect("it is synced");
                        dies_checkpointing(&on, &other);
                        other.catch_up().expect("it follows");
                    }
                    for round in 3..5 {
                        for n in 0..80 {
                            put(&mut other, n, round);
                        }
                    }
                    *noted.borrow_mut() = true;
                },
                || answered = Some(hold.checkpoint().expect("no sync failed")),
            );
            let newest = hold.lock_file().checkpoints().0;
            if *committed.borrow() && newest == of {
                assert_eq!(answered, Some(Some(of)), "call {call}");
                across += 1;
                let mut process = machine.process();
                let mut journal = Journal::open(&mut process, WHICH, LEAST).expect("it is found");
                let mut reading = journal.read();
                while let Some((_, record)) = reading.next(&mut process).expect("it is read") {
                    if let Kind::Checkpoint { seq, root, space, .. } = record.kind {
                        let mut tree = Db::open(process.data().expect("there is data")).expect("it opens");
                        let whole = tree.follow(seq, root, space).and_then(|()| tree.verify(Seq::NONE));
                        assert_eq!(whole, Ok(()), "call {call}: {seq:?}");
                    }
                }
            }
            if !more {
                break;
            }
        }
        assert!(across > 3, "another {another}: {across}");
    }
    ran_between("the_first_checkpoint_s_pages_are_held_as_it_is_taken");
}

/// A checkpointer dies before it publishes, and the next is the first published: an open does not take the other, which
/// nothing holds, for held before it.
#[test]
fn what_is_held_before_the_newest_is_what_its_record_says() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    for n in 0..80 {
        put(&mut hold, n, 1);
    }
    hold.sync().expect("it is synced");
    dies_checkpointing(&machine, &hold);
    hold.catch_up().expect("it follows");
    put(&mut hold, 0, 2);
    let newest = hold.checkpoint().expect("a checkpoint").expect("there is something newer");
    closed(&machine, hold);
    let mut again = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
    assert_eq!(again.lock_file().checkpoints(), (newest, Seq::NONE));
    // And where one is, it is held, and walked no further than.
    put(&mut again, 0, 3);
    let next = again.checkpoint().expect("a checkpoint").expect("there is something newer");
    closed(&machine, again);
    let mut again = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
    assert_eq!(again.lock_file().checkpoints(), (next, newest));
    // Once it has written, its epoch record says the same.
    put(&mut again, 0, 4);
    closed(&machine, again);
    assert_eq!(marks(&machine).last(), Some(&(false, next)));
    let again = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
    assert_eq!(again.lock_file().checkpoints(), (next, newest));
}

/// Three checkpoints, the newest of which lied: the open stands on the second alone, and so does every one after it, and a
/// recovery with it attached, whether or not it has written, though the first's record is there.
#[test]
fn what_was_fallen_back_to_stands_alone_until_the_next() {
    for (writes, fails) in [(false, false), (false, true), (true, false), (true, true)] {
        let at = format!("writes {writes}, fails {fails}");
        let machine = Machine::new();
        machine.sync_as(Syncing::AsLinux);
        let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        let mut taken = Vec::new();
        for round in 0..3 {
            for n in 0..20 {
                put(&mut hold, n, round);
            }
            taken.push(hold.checkpoint().expect("a checkpoint").expect("there is something newer"));
        }
        let newest = root(&hold);
        put(&mut hold, 0, 9);
        put(&mut hold, 1, 9);
        closed(&machine, hold);
        lied(&machine, newest);
        let mut again = Hold::open(machine.process(), WHICH, LEAST).expect("it falls back");
        assert_eq!(again.lock_file().checkpoints(), (taken[1], Seq::NONE), "{at}");
        if writes {
            put(&mut again, 2, 9);
        }
        if fails {
            // The sync of what is not known durable is refused.
            machine.refuse_next_sync(Name::Segment(again.journal().tail().segment));
            assert_eq!(again.sync(), Err(Error::Poisoned), "{at}");
            again.recover().unwrap_or_else(|failed| panic!("{at}: {failed:?}"));
            assert_eq!(again.lock_file().checkpoints(), (taken[1], Seq::NONE), "{at}");
        }
        closed(&machine, again);
        let mut again = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
        assert!(marks(&machine).contains(&(true, taken[0])), "{at}");
        assert_eq!(again.lock_file().checkpoints(), (taken[1], Seq::NONE), "{at}");
        put(&mut again, 3, 9);
        let next = again.checkpoint().expect("a checkpoint").expect("there is something newer");
        assert_eq!(again.lock_file().checkpoints(), (next, taken[1]), "{at}");
    }
}

/// An open falls back from a checkpoint that lied and takes one of the same commit, which is the one that counts: the next
/// to lie is fallen back from to it.
#[test]
fn of_two_checkpoints_of_one_commit_the_last_counts() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    hold.set_lease(u64::MAX / 2);
    for n in 0..80 {
        put(&mut hold, n, 1);
    }
    // A reader holds back what the replay will be given, so that it is laid out elsewhere.
    let mut other = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
    let reader = other.read().expect("it begins");
    for n in 0..80 {
        put(&mut hold, n, 2);
    }
    hold.checkpoint().expect("a checkpoint").expect("there is something newer");
    for n in 0..80 {
        put(&mut hold, n, 3);
    }
    hold.checkpoint().expect("a checkpoint").expect("there is something newer");
    let (second, at) = (hold.lock_file().checkpoints().0, root(&hold));
    drop(reader);
    closed(&machine, other);
    closed(&machine, hold);
    machine.restart(0);
    lied(&machine, at);
    let mut again = Hold::open(machine.process(), WHICH, LEAST).expect("it falls back");
    assert_ne!(root(&again), at, "it is laid out again");
    assert_eq!(again.checkpoint(), Ok(Some(second)), "of the same commit");
    put(&mut again, 0, 9);
    let third = again.checkpoint().expect("a checkpoint").expect("there is something newer");
    assert_eq!(again.lock_file().checkpoints(), (third, second));
    let at = root(&again);
    let rows = wanted(&mut again);
    closed(&machine, again);
    machine.restart(1);
    lied(&machine, at);
    let mut again = Hold::open(machine.process(), WHICH, LEAST).expect("it falls back again");
    assert_eq!(again.lock_file().checkpoints(), (second, Seq::NONE));
    assert!(wanted(&mut again) == rows);
}

/// An epoch's record is on the medium and its commit is not, and the session's checkpoint lied. The open falls back to one
/// whose process died before publishing it, and takes one of the same commit again: what is held before that is what its
/// own record says, and not what the epoch record before it does.
#[test]
fn what_is_before_one_taken_again_is_what_its_own_record_says() {
    let mut reached = 0;
    for call in 0.. {
        let machine = Machine::new();
        let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        for n in 0..80 {
            put(&mut hold, n, 1);
        }
        hold.checkpoint().expect("a checkpoint").expect("there is something newer");
        put(&mut hold, 0, 2);
        hold.sync().expect("it is synced");
        let between = hold.lock_file().committed();
        dies_checkpointing(&machine, &hold);
        hold.catch_up().expect("it follows");
        put(&mut hold, 1, 3);
        let newest = hold.checkpoint().expect("a checkpoint").expect("there is something newer");
        let at = root(&hold);
        let part: Part = Box::new(move |process: &mut Process| {
            let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
            hold.begin_epoch(2, Some((newest.epoch(), newest.place()))).expect("it is begun");
        });
        let outcome = schedule::run(&machine, 1, Deaths::At { nth: 0, call }, vec![part]);
        let died = matches!(outcome.ended.values().next(), Some(Ended::Died(_)));
        machine.restart(0);
        lied(&machine, at);
        let mut again = Hold::open(machine.process(), WHICH, LEAST).expect("it falls back");
        assert_eq!(again.lock_file().checkpoints(), (between, Seq::NONE), "call {call}");
        let begun = marks(&machine).last() == Some(&(false, newest));
        if again.lock_file().committed() == newest {
            assert_eq!(again.checkpoint(), Ok(Some(newest)), "call {call}");
            assert_eq!(again.lock_file().checkpoints(), (newest, between), "call {call}");
            closed(&machine, again);
            let again = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
            assert_eq!(again.lock_file().checkpoints(), (newest, between), "call {call}");
            reached += u32::from(begun);
        }
        if !died {
            break;
        }
    }
    assert!(reached > 0);
}

/// Two checkpointers and a writer, in an order drawn from a seed: what the newest record of the journal says is before it
/// is what the lock file has before it, where it was published.
#[test]
fn a_checkpoint_is_published_over_what_its_record_says_is_before_it() {
    let (mut twice, mut published) = (0, 0);
    for seed in 0..400 {
        let machine = Machine::new();
        let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        for n in 0..10 {
            put(&mut hold, n, 1);
        }
        hold.checkpoint().expect("a checkpoint").expect("there is something newer");
        let parts: Vec<Part> = (0..3)
            .map(|who: u8| -> Part {
                Box::new(move |process: &mut Process| {
                    let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
                    for n in 0..4 {
                        if who == 0 {
                            hold.transact(|db| db.put(b"t", &[40 + n], &[n; 100]).map(|_| ())).expect("it is made");
                        } else {
                            hold.checkpoint().expect("no sync failed");
                        }
                    }
                })
            })
            .collect();
        let outcome = schedule::run(&machine, seed, Deaths::None, parts);
        assert!(outcome.ended.values().all(|ended| *ended == Ended::Finished), "seed {seed}: {:?}", outcome.ended);
        let (newest, previous) = hold.lock_file().checkpoints();
        let mut process = machine.process();
        let mut journal = Journal::open(&mut process, WHICH, LEAST).expect("it is found");
        let mut reading = journal.read();
        let mut said = Vec::new();
        while let Some((_, record)) = reading.next(&mut process).expect("it is read") {
            if let Kind::Checkpoint { seq, before, .. } = record.kind {
                said.push((seq, before));
            }
        }
        assert!(said.contains(&(newest, previous)), "seed {seed}: {newest:?} over {previous:?}, of {said:?}");
        published += 1;
        twice += u32::from(said.len() > 3);
    }
    assert!(published > 300 && twice > 50, "{published} published, {twice} of more than two");
}
