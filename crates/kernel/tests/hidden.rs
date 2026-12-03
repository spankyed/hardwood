//! A checkpoint whose record was refused its sync was never published, and hides none that was.

mod between;

use std::cell::RefCell;
use std::rc::Rc;

use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Error, Hold};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::{File, How, Lock, System};
use hardwood_kernel::tree::At;
use hardwood_sim::Syncing;
use hardwood_sim::machine::{Machine, Name, Process};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;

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
    let (mut expired, mut whole) = (0, 0);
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
                if !by.system().lock(Lock::Writer, How::Exclusive, false).expect("it is asked") {
                    return;
                }
                by.system().unlock(Lock::Writer).expect("it is let go");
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
            let now = other.borrow().lock_file().checkpoints();
            assert_eq!(now, stood, "call {call}: answered {answered:?}");
            expired += 1;
        }
        whole += u32::from(matches!(answered, Some(Ok(Some(_)))));
        if !more {
            break;
        }
    }
    assert!(expired > 10 && whole > 0, "{expired} expired, {whole} whole");
}
