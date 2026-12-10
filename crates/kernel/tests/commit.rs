//! A commit by any process over the simulated machine: each process builds on the others' commits, and a writer
//! that dies at any one of its calls leaves either its commit, published whole by the next writer, or nothing of
//! it.

use hardwood_format::journal::{Kind, Op, Record};
use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Error, Hold};
use hardwood_kernel::journal::{Journal, LEAST};
use hardwood_kernel::system::System as _;
use hardwood_kernel::tree::At;
use hardwood_sim::machine::{Machine, Name, Process};
use hardwood_sim::schedule::{self, Deaths, Ended, Part};
use std::ops::Bound;

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;

fn get(hold: &mut Hold<Process>, key: &[u8]) -> Option<Vec<u8>> {
    hold.tree().get(At::Newest, b"t", key).expect("it is read")
}

#[test]
fn each_process_builds_on_the_commits_of_the_others() {
    let machine = Machine::new();
    let mut one = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let mut other = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    assert_eq!(one.transact(|db| db.put(b"t", b"a", b"1")).map(|(seq, _)| seq), Ok(Seq::new(1, 2)));
    assert_eq!(other.transact(|db| db.put(b"t", b"b", b"2")).map(|(seq, _)| seq), Ok(Seq::new(1, 3)));
    assert_eq!(one.transact(|db| db.delete(b"t", b"b")), Ok((Seq::new(1, 4), true)));
    assert_eq!(other.catch_up(), Ok(Seq::new(1, 4)));
    assert_eq!((get(&mut other, b"a"), get(&mut other, b"b")), (Some(b"1".to_vec()), None));
    // A write refused commits nothing, and the next is the number after the last that was made.
    let refused = other.transact(|db| db.rename(b"absent", b"x"));
    assert!(matches!(refused, Err(Error::Tree(_))), "{refused:?}");
    assert_eq!(other.transact(|db| db.put(b"t", b"c", b"3")).map(|(seq, _)| seq), Ok(Seq::new(1, 5)));
    assert_eq!(one.catch_up(), Ok(Seq::new(1, 5)));
    assert_eq!(get(&mut one, b"c"), Some(b"3".to_vec()));
    assert!(!one.lock_file().state().in_progress);
}

/// Whether the journal holds a whole record of commit `seq`, as read from its files and not by any hold.
fn recorded(machine: &Machine, seq: Seq) -> bool {
    let mut process = machine.process();
    let mut journal = Journal::open(&mut process, WHICH, LEAST).expect("it is there");
    let mut reading = journal.read();
    let mut found = false;
    while let Some((_, record)) = reading.next(&mut process).expect("the system answers") {
        found |= matches!(record.kind, Kind::Commit { seq: said, .. } if said == seq);
    }
    found
}

/// A database with commit 1 made, and a process that is to write commit 2 dying at its call numbered `call`.
/// Say whether it died, and then what the next writer finds: the committed number and the value it wrote.
fn dies_at(call: Option<u64>) -> (Ended, Seq, Option<Vec<u8>>) {
    let machine = Machine::new();
    let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    maker.transact(|db| db.put(b"t", b"before", b"it")).expect("it is committed");
    let part: Part = Box::new(|process: &mut Process| {
        let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
        let _ = hold.transact(|db| db.put(b"t", b"x", &[7; 300]));
    });
    let deaths = call.map_or(Deaths::None, |call| Deaths::At { nth: 0, call });
    let outcome = schedule::run(&machine, 1, deaths, vec![part]);
    assert_eq!(outcome.finding, None);
    let ended = *outcome.ended.values().next().expect("it ran");
    for (lock, process) in machine.held_by_the_dead() {
        machine.let_go(lock, process);
    }
    // A record that is whole is a commit, and one that is not is nothing.
    let whole = recorded(&machine, Seq::new(1, 3));
    let mut next = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    let committed = next.catch_up().expect("the next writer goes on");
    let x = get(&mut next, b"x");
    assert_eq!(get(&mut next, b"before"), Some(b"it".to_vec()), "{call:?}");
    assert_eq!(committed == Seq::new(1, 3), whole, "{call:?}: the commit is made exactly when its record is whole");
    // And readers are told it: the root word and the committed number are the copy in use's.
    let lock = next.lock_file();
    let copy = lock.words(lock.state().in_use);
    assert_eq!((lock.committed(), copy.committed), (committed, committed), "{call:?}");
    assert_eq!(lock.root(), copy.catalog.map(|(child, height)| (child.page, height)), "{call:?}");
    assert!(!lock.state().in_progress, "{call:?}");
    // What the next writer builds is built on what it found.
    let (seq, _) = next.transact(|db| db.put(b"t", b"after", b"too")).expect("it is committed");
    assert_eq!(seq, committed.next().expect("there is room"));
    let mut last = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    assert_eq!(last.catch_up(), Ok(seq));
    assert_eq!((get(&mut last, b"x"), get(&mut last, b"after")), (x.clone(), Some(b"too".to_vec())));
    assert!(!last.lock_file().state().in_progress);
    (ended, committed, x)
}

#[test]
fn a_writer_that_dies_at_any_call_leaves_its_commit_whole_or_not_at_all() {
    let (ended, committed, x) = dies_at(None);
    assert_eq!((ended, committed, x.as_deref()), (Ended::Finished, Seq::new(1, 3), Some(&[7; 300][..])));
    let (mut lost, mut kept, mut made) = (0, 0, false);
    for call in 0.. {
        let (ended, committed, x) = dies_at(Some(call));
        match (committed, x) {
            (seq, None) if seq == Seq::new(1, 2) => {
                assert!(!made, "call {call}: the commit was found made by an earlier death and not by this one");
                lost += 1;
            }
            (seq, Some(value)) if seq == Seq::new(1, 3) => {
                assert_eq!(value, [7; 300], "call {call}");
                made = true;
                kept += 1;
            }
            other => panic!("call {call}: {other:?}"),
        }
        if ended == Ended::Finished {
            break;
        }
    }
    // Some deaths come before the record is whole and some after: both are reached.
    assert!(lost > 0 && kept > 0, "{lost} lost, {kept} kept");
    eprintln!("commit: a writer dying at each of its calls: {lost} left nothing, {kept} left the commit");
}

/// A whole record at the tail that is not the next commit is not one: nothing a writer appends there is numbered
/// so, and the next writer writes over it.
#[test]
fn a_record_at_the_tail_that_is_not_the_next_commit_is_written_over() {
    let machine = Machine::new();
    let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    maker.transact(|db| db.put(b"t", b"before", b"it")).expect("it is committed");
    let copy = maker.lock_file().words(maker.lock_file().state().in_use);
    let mut process = machine.process();
    let mut journal = Journal::open(&mut process, WHICH, LEAST).expect("it is there");
    journal.at(copy.tail, copy.chain);
    let put = [Op::Put { tree: b"t", key: b"x", value: b"y" }];
    let kind = Kind::Commit { seq: Seq::new(1, 5), content: [0; 16] };
    journal.append(&mut process, kind, 1, Seq::NONE, &put).expect("it is appended");
    maker.lock_file().begin();
    let mut next = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    assert_eq!(next.catch_up(), Ok(Seq::new(1, 2)));
    assert_eq!(get(&mut next, b"x"), None);
    assert!(!next.lock_file().state().in_progress);
    assert_eq!(next.transact(|db| db.put(b"t", b"z", b"1")).map(|(seq, _)| seq), Ok(Seq::new(1, 3)));
    assert!(!recorded(&machine, Seq::new(1, 5)), "it is written over");
}

/// A write is refused, before anything is written, if its record would be more than a record may be, and taken
/// if it is exactly that. A value no record holds is linked (`Db::put`), so what is refused is a key no
/// record holds.
#[test]
fn a_write_more_than_a_record_holds_is_refused_and_one_that_fits_exactly_is_made() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    // A header of 40, a commit's 24, and a put of a tree of one byte, a key of one and the value.
    let fits = Record::MOST - 40 - 24 - (1 + 5 + 5 + 4);
    let refused = hold.transact(|db| db.put(b"t", &vec![1; fits + 1], b"v"));
    assert_eq!(refused.map(|(seq, _)| seq), Err(Error::TooLarge));
    assert!(!hold.lock_file().state().in_progress);
    assert_eq!(hold.transact(|db| db.put(b"t", b"k", &vec![2; fits])).map(|(seq, _)| seq), Ok(Seq::new(1, 2)));
    assert_eq!(get(&mut hold, b"k").map(|value| value.len()), Some(fits));
}

/// The kinds of the records of the transaction committed as `seq`, in order, as read from the journal's files: its
/// parts and then its commit, and not the seal of a segment it went on past.
fn records_of(machine: &Machine, seq: Seq) -> Vec<Kind> {
    let mut process = machine.process();
    let mut journal = Journal::open(&mut process, WHICH, LEAST).expect("it is there");
    let mut reading = journal.read();
    let mut since = Vec::new();
    while let Some((_, record)) = reading.next(&mut process).expect("the system answers") {
        match record.kind {
            Kind::Commit { seq: said, .. } if said == seq => {
                since.push(record.kind);
                return since;
            }
            Kind::Part => since.push(record.kind),
            Kind::Seal { .. } => {}
            _ => since.clear(),
        }
    }
    panic!("commit {seq:?} is not recorded")
}

/// A transaction is cut into more records only where its operations do not fit in one: of many small operations, or of
/// one that fills a record to its last byte, it is one record, its commit, with no part before it.
#[test]
fn a_transaction_that_fits_in_a_record_is_one_record() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    // The tree is made first: its making is an operation too.
    hold.transact(|db| db.put(b"t", b"a", b"0")).expect("it is committed");
    // As in the write that fits exactly above: a header, a commit's fields and one put.
    let fits = Record::MOST - 40 - 24 - (1 + 5 + 5 + 4);
    let (exactly, _) = hold.transact(|db| db.put(b"t", b"k", &vec![2; fits])).expect("it is committed");
    // About two thirds of a record, in two thousand operations.
    let (many, ()) = hold
        .transact(|db| (0..2000_u32).try_for_each(|n| db.put(b"t", &n.to_be_bytes(), &[3; 300]).map(|_| ())))
        .expect("it is committed");
    for seq in [exactly, many] {
        let kinds = records_of(&machine, seq);
        assert!(matches!(kinds[..], [Kind::Commit { .. }]), "{seq:?}: {kinds:?}");
    }
    // One more operation than a record holds is two records: a part, then the commit.
    let (over, ()) = hold
        .transact(|db| {
            db.put(b"t", b"k", &vec![4; fits])?;
            db.put(b"t", b"j", b"1").map(|_| ())
        })
        .expect("it is committed");
    let kinds = records_of(&machine, over);
    assert!(matches!(kinds[..], [Kind::Part, Kind::Commit { .. }]), "{kinds:?}");
}

/// A process following another's commit that a checkpoint covers, refused a read of the data file at any of its calls,
/// is told so, and the session goes on: nothing was given up on, and nothing is a recovery's to make again. Once the
/// system answers, it follows.
#[test]
fn a_follow_refused_a_read_of_a_checkpointed_commit_does_not_end_the_session() {
    let mut refused = 0;
    for after in 0.. {
        let machine = Machine::new();
        let mut one = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        let mut other = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
        other.catch_up().expect("it follows");
        let (last, ()) = one
            .transact(|db| (0..300_u32).try_for_each(|n| db.put(b"t", &n.to_be_bytes(), &[5; 100]).map(|_| ())))
            .expect("it is committed");
        assert_eq!(one.checkpoint(), Ok(Some(last)));
        machine.refuse_after(|name| matches!(name, Name::Data), Some(after));
        let followed = other.catch_up();
        machine.refuse_after(|_| false, None);
        assert!(!other.lock_file().generation().poisoned, "refused after {after}: {followed:?}");
        if followed == Ok(last) {
            break;
        }
        assert!(matches!(followed, Err(Error::Tree(_))), "refused after {after}: {followed:?}");
        refused += 1;
        assert_eq!(other.catch_up(), Ok(last), "refused after {after}");
        assert_eq!(get(&mut other, &7_u32.to_be_bytes()), Some(vec![5; 100]), "refused after {after}");
        assert_eq!(one.transact(|db| db.put(b"t", b"x", b"1")).map(|(seq, _)| seq), Ok(last.next().expect("room")));
    }
    assert!(refused > 0);
}

#[test]
fn what_a_hold_and_its_errors_say_of_themselves() {
    let machine = Machine::new();
    let hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let said = format!("{hold:?}");
    assert!(said.contains("Hold") && said.contains("epoch: 1"), "{said}");
    for (error, says) in [
        (Error::TooLarge, "a write did more than a record holds"),
        (Error::Unknown, "the record's append failed: the commit may or may not be made"),
        (Error::Poisoned, "the session is to be recovered"),
        (Error::NotLaidOut, "the lock file is not laid out for this database"),
        (Error::System(hardwood_kernel::system::Fault::Full), "the system has no room"),
    ] {
        assert_eq!(error.to_string(), says);
    }
    assert!(Error::Replayed { seq: Seq::new(1, 2) }.to_string().starts_with("commit "));
    assert_eq!(
        Error::from(hardwood_kernel::journal::Error::System(hardwood_kernel::system::Fault::Full)),
        Error::System(hardwood_kernel::system::Fault::Full)
    );
}

/// The data file is grown by whichever process needs more of it, and a process's own idea of how long it is goes
/// stale once another has grown it further than any commit says it gives out, as a write that spills does: a
/// process that last wrote when the file was short writes after that, and its commit is made, the file never
/// asked to be shorter.
#[test]
fn a_process_writes_after_another_has_grown_the_file() {
    use hardwood_kernel::system::{File, System};
    use hardwood_sim::machine::Name;
    let machine = Machine::new();
    let mut early = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    early.transact(|db| db.put(b"t", b"early", b"1").map(|_| ())).expect("it is committed");
    let mut grower = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    grower.transact(|db| db.put(b"t", b"grown", &[1; 300 << 10]).map(|_| ())).expect("it is committed");
    // The other grows the file far past what its commit gives out.
    let mut data = grower.system().data().expect("it is there");
    let grown = data.len() + 1_000 * u64::from(PAGE);
    data.grow(grown).expect("it grows");
    early.transact(|db| db.put(b"t", b"later", b"2").map(|_| ())).expect("the file is not asked to be shorter");
    early.transact(|db| db.put(b"t", b"large", &[7; 300 << 10]).map(|_| ())).expect("nor when this one grows it");
    assert!(machine.bytes(Name::Data).expect("there").len() as u64 >= grown);
    assert_eq!(get(&mut early, b"large"), Some(vec![7; 300 << 10]));
}

/// A process that waits for a commit after the one it has seen hears the next one, whoever makes it, in every
/// order a seed draws: it sleeps on the wake word and misses no commit.
#[test]
fn a_process_waiting_for_a_commit_hears_the_next_one_made_by_another() {
    use std::sync::{Arc, Mutex};
    for seed in 0..32 {
        let machine = Machine::new();
        let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        let (seen, ()) = maker.transact(|db| db.put(b"t", b"a", b"1").map(|_| ())).expect("it is committed");
        drop(maker);
        let heard = Arc::new(Mutex::new(None));
        let made = Arc::new(Mutex::new(None));
        let (into, by) = (Arc::clone(&heard), Arc::clone(&made));
        let parts: Vec<Part> = vec![
            Box::new(move |process: &mut Process| {
                let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
                *into.lock().expect("held") = Some(hold.wait_for(seen, u64::MAX));
            }),
            Box::new(move |process: &mut Process| {
                let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
                let (seq, ()) = hold.transact(|db| db.put(b"t", b"b", b"2").map(|_| ())).expect("it is committed");
                *by.lock().expect("held") = Some(seq);
            }),
        ];
        let outcome = schedule::run(&machine, seed, Deaths::None, parts);
        assert_eq!(outcome.finding, None, "seed {seed}: a waiter that never woke");
        let made = made.lock().expect("held").expect("it committed");
        assert_eq!(*heard.lock().expect("held"), Some(Ok(Some(made))), "seed {seed}");
    }
}

/// A wait given a time says a commit there is however little time is left, and nothing once the system's clock has
/// passed the time, though no commit is made and nothing wakes it: in every order a seed draws, beside a process
/// that does nothing but look at the clock while it moves.
#[test]
fn a_wait_given_a_time_says_nothing_once_the_clock_has_passed_it() {
    use std::sync::{Arc, Mutex};
    for seed in 0..16 {
        let machine = Machine::new();
        let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        let (seen, ()) = maker.transact(|db| db.put(b"t", b"a", b"1").map(|_| ())).expect("it is committed");
        assert_eq!(maker.wait_for(Seq::NONE, 0), Ok(Some(seen)), "a commit there is is said at no time left");
        assert_eq!(maker.wait_for(seen, 0), Ok(None));
        drop(maker);
        let heard = Arc::new(Mutex::new(None));
        let into = Arc::clone(&heard);
        let parts: Vec<Part> = vec![
            Box::new(move |process: &mut Process| {
                let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
                let began = hold.system().now();
                let waited = hold.wait_for(seen, 60_000);
                *into.lock().expect("held") = Some((waited, hold.system().now() - began));
            }),
            Box::new(move |process: &mut Process| {
                for _ in 0..400 {
                    process.now();
                }
            }),
        ];
        let outcome = schedule::run(&machine, seed, Deaths::None, parts);
        assert_eq!(outcome.finding, None, "seed {seed}");
        let (waited, took) = heard.lock().expect("held").take().expect("it waited");
        assert_eq!(waited, Ok(None), "seed {seed}");
        assert!(took >= 60_000, "seed {seed}: {took}");
    }
}

/// A wait whose time runs out as a commit is published loses no commit: what it slept through was the commit's wake,
/// and the next wait for the same number answers the commit at once, since it is the number that is read and not the
/// wake (D1). In every order a seed draws, a wait runs beside a process that commits; the waiter then looks at the
/// clock until the commit is made, and waits again for the same number with no time at all. The schedule moves the
/// clock thirty seconds at a time, now and then, so the times given are one to eight of those: some run out before
/// the commit and some do not.
#[test]
fn a_wait_whose_time_ran_out_as_a_commit_was_made_loses_no_commit() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    let (mut ran_out, mut answered) = (0, 0);
    for seed in 0..32_u64 {
        let within = 30_000 << (seed % 4);
        let machine = Machine::new();
        let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        let (seen, ()) = maker.transact(|db| db.put(b"t", b"a", b"1").map(|_| ())).expect("it is committed");
        drop(maker);
        let (heard, made, done) =
            (Arc::new(Mutex::new(None)), Arc::new(Mutex::new(None)), Arc::new(AtomicBool::new(false)));
        let (into, made_into, done_by, done_seen) =
            (Arc::clone(&heard), Arc::clone(&made), Arc::clone(&done), Arc::clone(&done));
        let parts: Vec<Part> = vec![
            Box::new(move |process: &mut Process| {
                let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
                let first = hold.wait_for(seen, within);
                while !done_seen.load(Ordering::SeqCst) {
                    hold.system().now();
                }
                let then = hold.wait_for(seen, 0);
                *into.lock().expect("held") = Some((first, then));
            }),
            Box::new(move |process: &mut Process| {
                let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
                let (seq, ()) = hold.transact(|db| db.put(b"t", b"b", b"2").map(|_| ())).expect("it is committed");
                *made_into.lock().expect("held") = Some(seq);
                done_by.store(true, Ordering::SeqCst);
            }),
        ];
        let outcome = schedule::run(&machine, seed, Deaths::None, parts);
        assert_eq!(outcome.finding, None, "seed {seed}");
        let (first, then) = heard.lock().expect("held").take().expect("it waited");
        let made = made.lock().expect("held").take().expect("it committed");
        assert_eq!(then, Ok(Some(made)), "seed {seed}: the commit is answered at once after the time ran out");
        match first {
            Ok(None) => ran_out += 1,
            Ok(Some(seq)) => {
                assert_eq!(seq, made, "seed {seed}");
                answered += 1;
            }
            Err(refused) => panic!("seed {seed}: {refused:?}"),
        }
    }
    assert!(ran_out > 0 && answered > 0, "{ran_out} waits ran out and {answered} were answered the commit");
    eprintln!("commit: of 32 orders, {ran_out} waits ran out before the commit and {answered} were answered it");
}

/// A writer killed at any call of a commit that grows the data file may have grown it past what any commit gives
/// out: a process that last wrote when the file was short writes after it, each time, and the file is never asked
/// to be shorter.
#[test]
fn a_process_writes_after_a_writer_killed_as_it_grew_the_file() {
    use std::sync::{Arc, Mutex};

    use hardwood_sim::machine::Name;
    let (mut died, mut longer) = (0, 0);
    for call in 0.. {
        let machine = Machine::new();
        let mut early = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        early.transact(|db| db.put(b"t", b"early", b"1").map(|_| ())).expect("it is committed");
        let short = machine.bytes(Name::Data).expect("it is there").len();
        let outcome = Arc::new(Mutex::new(None));
        let into = Arc::clone(&outcome);
        let part: Part = Box::new(move |process: &mut Process| {
            let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it is laid out");
            hold.transact(|db| db.put(b"t", b"grown", &vec![1; 900 << 10]).map(|_| ())).expect("it is committed");
            *into.lock().expect("held") = Some(());
        });
        schedule::run(&machine, 1, Deaths::At { nth: 0, call }, vec![part]);
        let finished = outcome.lock().expect("held").is_some();
        for (lock, process) in machine.held_by_the_dead() {
            machine.let_go(lock, process);
        }
        longer += usize::from(!finished && machine.bytes(Name::Data).expect("it is there").len() > short);
        // Each of a size of its own, for the ends it asks the file to reach to lie short of where the file ends.
        for (n, size) in [(1u8, 100), (2, 100 << 10), (3, 400 << 10)] {
            early
                .transact(|db| db.put(b"t", &[n], &vec![n; size]).map(|_| ()))
                .unwrap_or_else(|refused| panic!("killed at call {call}, {size} bytes: {refused:?}"));
        }
        assert_eq!(get(&mut early, &[3]), Some(vec![3; 400 << 10]), "killed at call {call}");
        if finished {
            break;
        }
        died += 1;
    }
    assert!(died > 20 && longer > 0, "{died} died, {longer} of them with the file grown");
}

/// A write held open across calls commits as a closure's does: its number, what it wrote, and the in-progress word
/// cleared; the next write, of either kind, takes the number after it.
#[test]
fn a_write_held_open_commits_as_a_closure_s_does() {
    let machine = Machine::new();
    let mut one = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let mut other = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    assert_eq!(one.begin(), Ok(Seq::new(1, 2)));
    assert!(one.writing() && one.lock_file().state().in_progress);
    one.tree().put(b"t", b"a", b"1").expect("it is put");
    assert_eq!(one.commit(), Ok(Seq::new(1, 2)));
    assert!(!one.writing() && !one.lock_file().state().in_progress);
    assert_eq!(other.transact(|db| db.put(b"t", b"b", b"2")).map(|(seq, _)| seq), Ok(Seq::new(1, 3)));
    assert_eq!(get(&mut other, b"a"), Some(b"1".to_vec()));
    assert_eq!(one.begin(), Ok(Seq::new(1, 4)), "it follows what the other committed");
    one.tree().put(b"t", b"c", b"3").expect("it is put");
    assert_eq!(one.commit(), Ok(Seq::new(1, 4)));
}

/// While a write is held open, whatever else of its process would take the writer lock is refused, and does not
/// wait on a lock its own process holds; once it is committed, they are made.
#[test]
fn while_a_write_is_held_open_its_process_takes_the_lock_for_nothing_else() {
    let machine = Machine::new();
    let mut one = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    one.begin().expect("it begins");
    let open = Err(Error::Tree(hardwood_kernel::tree::Error::WriteOpen));
    assert_eq!(one.begin(), open);
    assert_eq!(one.transact(|db| db.put(b"t", b"a", b"1")).map(|(seq, _)| seq), open);
    assert_eq!(one.catch_up(), open);
    assert_eq!(one.lease(1).map(|_| ()), open.map(|_| ()));
    assert_eq!(one.checkpoint().map(|_| ()), open.map(|_| ()));
    assert!(one.writing(), "the write is open still");
    one.tree().put(b"t", b"held", b"0").expect("it is put");
    assert_eq!(one.commit(), Ok(Seq::new(1, 2)));
    assert_eq!(one.transact(|db| db.put(b"t", b"a", b"1")).map(|(seq, _)| seq), Ok(Seq::new(1, 3)));
}

/// A write given up commits nothing, clears the in-progress word, and lets the lock go: another process writes the
/// number it would have taken. Neither a commit nor a giving up is had of a write that is not open.
#[test]
fn a_write_held_open_and_given_up_commits_nothing() {
    let machine = Machine::new();
    let mut one = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let mut other = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    one.begin().expect("it begins");
    one.tree().put(b"t", b"a", b"1").expect("it is put");
    assert_eq!(one.give_up(), Ok(()));
    assert!(!one.writing() && !one.lock_file().state().in_progress);
    assert_eq!(other.transact(|db| db.put(b"t", b"b", b"2")).map(|(seq, _)| seq), Ok(Seq::new(1, 2)));
    assert_eq!(get(&mut other, b"a"), None);
    let none = Err(Error::Tree(hardwood_kernel::tree::Error::NoWrite));
    assert_eq!((one.commit(), one.give_up()), (none.map(|()| Seq::NONE), none));
}

/// A write that did nothing, or rolled back all it did, held open or a closure's, commits nothing: it says the newest
/// commit, takes no number, appends no record, and leaves no commit in progress. A delete, a cut or a drop that finds
/// nothing does nothing. One that says it maintains commits.
#[test]
fn a_write_that_does_nothing_commits_nothing() {
    let machine = Machine::new();
    let mut one = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let made = one.transact(|db| db.put(b"t", b"a", b"1")).expect("it is committed").0;
    assert_eq!(one.transact(|_| Ok(())), Ok((made, ())), "nothing done");
    let rolled_back = one.transact(|db| {
        let mark = db.savepoint()?;
        db.put(b"t", b"b", b"2")?;
        db.rollback(mark)
    });
    assert_eq!(rolled_back, Ok((made, ())), "all of it rolled back");
    let found_nothing = one.transact(|db| {
        let range = (Bound::Included(b"x".to_vec()), Bound::Unbounded);
        Ok((db.delete(b"t", b"b")?, db.delete_range(b"t", &range)?, db.drop_tree(b"none")?))
    });
    assert_eq!(found_nothing, Ok((made, (false, 0, false))), "what found nothing to take away did nothing");
    one.begin().expect("it begins");
    one.tree().put(b"t", b"c", b"3").expect("it is put");
    one.tree().delete(b"t", b"c").expect("it is deleted");
    assert_ne!(one.commit(), Ok(made), "undone by hand is done: a put and a delete");
    let (did, noted) = (one.lock_file().committed(), one.lock_file().noted());
    one.begin().expect("it begins");
    assert_eq!(one.commit(), Ok(did), "held open and nothing done");
    assert!(!one.writing() && !one.lock_file().state().in_progress);
    assert_eq!((one.lock_file().committed(), one.lock_file().noted()), (did, noted), "nothing published");
    assert!(!recorded(&machine, did.next().expect("a place")), "no record");
    let maintained = one.transact(|db| db.maintains()).expect("it is committed").0;
    assert_eq!(maintained, did.next().expect("a place"), "the number after: none was taken");
    assert_eq!(get(&mut one, b"b"), None);
}

/// A write held open and let go of as a thread that unwinds does leaves the in-progress word set, as a dead writer's:
/// the next writer, another process here, mends it, and nothing of it is committed.
#[test]
fn a_write_held_open_and_abandoned_is_mended_by_the_next_writer() {
    let machine = Machine::new();
    let mut one = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let mut other = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    one.begin().expect("it begins");
    one.tree().put(b"t", b"a", b"1").expect("it is put");
    one.abandon();
    assert!(!one.writing() && one.lock_file().state().in_progress, "left for the next writer to mend");
    let made = other.transact(|db| db.put(b"t", b"b", b"2")).map(|(seq, _)| seq).expect("it mends and writes");
    assert!(!other.lock_file().state().in_progress);
    assert_eq!((get(&mut other, b"a"), get(&mut other, b"b")), (None, Some(b"2".to_vec())));
    assert_eq!(one.catch_up(), Ok(made));
}

/// A process that wrote closes with what was committed checkpointed and durable.
#[test]
fn a_process_that_wrote_closes_with_its_commits_checkpointed_and_durable() {
    let machine = Machine::new();
    let mut one = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    one.transact(|db| db.put(b"t", b"a", b"1")).expect("it is committed");
    let committed = one.lock_file().committed();
    assert!(one.lock_file().checkpoints().0 < committed, "not checkpointed yet");
    one.close(true);
    assert_eq!((one.lock_file().checkpoints().0, one.lock_file().durable()), (committed, committed));
}

/// A process that wrote nothing takes no checkpoint as it closes, of what another committed; it makes it durable.
#[test]
fn a_process_that_wrote_nothing_closes_with_no_checkpoint_taken() {
    let machine = Machine::new();
    let mut one = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let mut other = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    one.transact(|db| db.put(b"t", b"a", b"1")).expect("it is committed");
    let (committed, checkpointed) = (one.lock_file().committed(), one.lock_file().checkpoints().0);
    assert!(checkpointed < committed, "not checkpointed yet");
    other.catch_up().expect("it follows");
    other.close(false);
    assert_eq!((other.lock_file().checkpoints().0, other.lock_file().durable()), (checkpointed, committed));
}
