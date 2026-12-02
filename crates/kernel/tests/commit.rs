//! A commit by any process over the simulated machine: each process builds on the others' commits, and a writer
//! that dies at any one of its calls leaves either its commit, published whole by the next writer, or nothing of
//! it.

use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Error, Hold};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::tree::At;
use hardwood_sim::machine::{Machine, Process};
use hardwood_sim::schedule::{self, Deaths, Ended, Part};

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
    assert_eq!(one.transact(|db| db.put(b"t", b"a", b"1")).map(|(seq, _)| seq), Ok(Seq::new(1, 1)));
    assert_eq!(other.transact(|db| db.put(b"t", b"b", b"2")).map(|(seq, _)| seq), Ok(Seq::new(1, 2)));
    assert_eq!(one.transact(|db| db.delete(b"t", b"b")), Ok((Seq::new(1, 3), true)));
    assert_eq!(other.catch_up(), Ok(Seq::new(1, 3)));
    assert_eq!((get(&mut other, b"a"), get(&mut other, b"b")), (Some(b"1".to_vec()), None));
    // A write refused commits nothing, and the next is the number after the last that was made.
    let refused = other.transact(|db| db.rename(b"absent", b"x"));
    assert!(matches!(refused, Err(Error::Tree(_))), "{refused:?}");
    assert_eq!(other.transact(|db| db.put(b"t", b"c", b"3")).map(|(seq, _)| seq), Ok(Seq::new(1, 4)));
    assert_eq!(one.catch_up(), Ok(Seq::new(1, 4)));
    assert_eq!(get(&mut one, b"c"), Some(b"3".to_vec()));
    assert!(!one.lock_file().state().in_progress);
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
    let mut next = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    let committed = next.catch_up().expect("the next writer goes on");
    let x = get(&mut next, b"x");
    assert_eq!(get(&mut next, b"before"), Some(b"it".to_vec()), "{call:?}");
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
    assert_eq!((ended, committed, x.as_deref()), (Ended::Finished, Seq::new(1, 2), Some(&[7; 300][..])));
    let (mut lost, mut kept, mut made) = (0, 0, false);
    for call in 0.. {
        let (ended, committed, x) = dies_at(Some(call));
        match (committed, x) {
            (seq, None) if seq == Seq::new(1, 1) => {
                assert!(!made, "call {call}: the commit was found made by an earlier death and not by this one");
                lost += 1;
            }
            (seq, Some(value)) if seq == Seq::new(1, 2) => {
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
