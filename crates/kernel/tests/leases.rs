//! Extents leased in the lock file: what is leased is given to nothing, whatever is committed, mended or recovered
//! meanwhile, and what nobody linked is free once its lease ends.

use crate::between;

use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Error, Hold, Lease};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::lockfile::LEASES;
use hardwood_kernel::system::{How, Lock, System};
use hardwood_kernel::tree::At;
use hardwood_sim::Syncing;
use hardwood_sim::machine::{Machine, Name, Process};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u64 = 4096;

fn made(machine: &Machine) -> Hold<Process> {
    Hold::make(machine.process(), PAGE as u32, WHICH, LEAST, 1).expect("it is made")
}

fn joined(machine: &Machine) -> Hold<Process> {
    Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins")
}

fn put(hold: &mut Hold<Process>, n: u8, with: u8, size: usize) -> Seq {
    hold.transact(|db| db.put(b"t", &[n], &vec![with; size]).map(|_| ())).expect("it is committed").0
}

/// What a leased extent is filled with.
fn filled(lease: &Lease, with: u8) -> Vec<u8> {
    vec![with; (lease.pages() * PAGE) as usize]
}

/// Whether a leased extent holds, on the machine, what it was filled with.
fn holds(machine: &Machine, lease: &Lease, with: u8) -> bool {
    let data = machine.bytes(Name::Data).expect("it is there");
    let at = (lease.first().get() * PAGE) as usize;
    data.get(at..at + (lease.pages() * PAGE) as usize) == Some(&filled(lease, with)[..])
}

fn gone(machine: &Machine, mut hold: Hold<Process>) {
    let me = hold.system().me();
    machine.kill(me);
    std::mem::forget(hold);
    for (lock, of) in machine.held_by_the_dead() {
        machine.let_go(lock, of);
    }
}

/// Every page before the end is the tree's, free, or waits: the free ones, with what is leased among them.
fn free(hold: &mut Hold<Process>) -> Vec<(u64, u64)> {
    hold.catch_up().expect("it follows");
    hold.tree().space().free_and_out()
}

/// What two processes lease, in what is free and past the end, is there after many commits of both, small and large, and
/// checkpoints; and every page leased is free again, by what is committed, once its lease has ended.
#[test]
fn what_is_leased_is_given_to_nothing_until_its_lease_ends() {
    let machine = Machine::new();
    let mut one = made(&machine);
    let mut two = joined(&machine);
    for round in 0..4 {
        for n in 0..40 {
            put(&mut one, n, round, 600);
        }
        one.checkpoint().expect("a checkpoint");
    }
    put(&mut one, 0, 9, 600);
    assert!(!free(&mut one).is_empty());
    let mut leases = Vec::new();
    for (nth, pages) in [1, 3, 8, 2, 100, 1, 40].into_iter().enumerate() {
        let by = if nth % 2 == 0 { &mut one } else { &mut two };
        let lease = by.lease(pages).expect("it is leased");
        // The file holds it as it is leased: filling it grows nothing.
        let before = machine.bytes(Name::Data).expect("it is there").len();
        assert!(before as u64 >= (lease.first().get() + pages) * PAGE);
        by.fill(&lease, 0, &filled(&lease, nth as u8 + 1)).expect("it is filled");
        assert_eq!(machine.bytes(Name::Data).expect("it is there").len(), before);
        leases.push((nth, lease));
        for n in 0..6 {
            put(&mut one, n, 10 + nth as u8, 600);
            put(&mut two, 50 + n, 10 + nth as u8, 9000);
        }
    }
    one.sync_fills().expect("it is synced");
    for (nth, (_, lease)) in leases.iter().enumerate() {
        for (_, other) in &leases[..nth] {
            let (at, to) = (lease.first().get(), lease.first().get() + lease.pages());
            assert!(to <= other.first().get() || other.first().get() + other.pages() <= at, "{lease:?} {other:?}");
        }
    }
    for round in 0..6 {
        for n in 0..40 {
            put(&mut one, n, 60 + round, 700);
            put(&mut two, n, 80 + round, 9000);
        }
        two.checkpoint().expect("a checkpoint");
    }
    for (nth, lease) in &leases {
        assert!(holds(&machine, lease, *nth as u8 + 1), "{lease:?}");
        let (at, to) = (lease.first().get(), lease.first().get() + lease.pages());
        let free = free(&mut two);
        assert!(free.iter().any(|(first, pages)| *first <= at && to <= first + pages), "{lease:?} is free by {free:?}");
    }
    let extents: Vec<(u64, u64)> = leases.iter().map(|(_, lease)| (lease.first().get(), lease.pages())).collect();
    for (nth, lease) in leases {
        if nth % 2 == 0 { &mut one } else { &mut two }.end_lease(lease).expect("it ends");
    }
    assert_eq!(one.lock_file().leases().count(), 0);
    // What was leased is given out: the file goes on as long as it is.
    let long = machine.bytes(Name::Data).expect("it is there").len();
    let mut again: Vec<Lease> = Vec::new();
    for (_, pages) in &extents {
        again.push(one.lease(*pages).expect("it is leased"));
    }
    assert_eq!(machine.bytes(Name::Data).expect("it is there").len(), long);
}

/// A commit that takes its pages past what is leased says that what it passed over is free, so that an extent past the end
/// whose lease ends with no link is not lost, by a process that knew nothing of the lease.
#[test]
fn what_is_passed_over_is_free() {
    for dies in [false, true] {
        let machine = Machine::new();
        let mut one = made(&machine);
        let mut two = joined(&machine);
        for n in 0..20 {
            put(&mut one, n, 1, 900);
        }
        let lease = one.lease(50).expect("it is leased");
        let (first, past) = (lease.first().get(), lease.first().get() + 50);
        // The other passes over it, and says the end is past it.
        for n in 0..20 {
            put(&mut two, n, 2, 9000);
        }
        if dies {
            gone(&machine, one);
        } else {
            one.end_lease(lease).expect("it ends");
        }
        // The next to lease is given what was leased: it is free by what was committed, and by nothing else.
        let mut three = joined(&machine);
        let again = three.lease(50).expect("it is leased");
        assert_eq!(again.first().get(), first, "dies {dies}: {past}");
        assert!(three.tree().space().free_and_out().iter().any(|(at, held)| *at <= first && past <= at + held));
    }
}

/// A lease goes with its process, found gone by the next to lease or to checkpoint; a living one's is left, whatever is
/// asked. And its entry is another's then.
#[test]
fn a_lease_goes_with_its_process_and_not_before() {
    for checkpoints in [false, true] {
        let machine = Machine::new();
        let mut one = made(&machine);
        let mut two = joined(&machine);
        let mut dies = joined(&machine);
        put(&mut one, 0, 1, 10);
        let kept = two.lease(3).expect("it is leased");
        two.fill(&kept, 0, &filled(&kept, 7)).expect("it is filled");
        let lost = dies.lease(4).expect("it is leased");
        assert_eq!(one.lock_file().leases().count(), 2);
        gone(&machine, dies);
        // A commit asks nobody, and spares both.
        for n in 0..20 {
            put(&mut one, n, 2, 9000);
        }
        assert_eq!(one.lock_file().leases().count(), 2);
        let mine = if checkpoints {
            one.checkpoint().expect("a checkpoint");
            None
        } else {
            Some(one.lease(1).expect("it is leased"))
        };
        let leases: Vec<_> = one.lock_file().leases().map(|(_, _, extent)| extent).collect();
        assert!(!leases.contains(&(lost.first().get(), 4)), "{leases:?}");
        assert!(leases.contains(&(kept.first().get(), 3)), "{leases:?}");
        assert_eq!(leases.len(), 1 + usize::from(mine.is_some()));
        assert!(holds(&machine, &kept, 7));
    }
}

/// Every entry taken by the living, there is no lease to be had, and nothing is changed by asking; with one's process
/// gone there is.
#[test]
fn a_table_taken_by_the_living_gives_no_lease() {
    let machine = Machine::new();
    let mut one = made(&machine);
    let mut dies = joined(&machine);
    put(&mut one, 0, 1, 10);
    let _last = dies.lease(2).expect("it is leased");
    let mut leases = Vec::new();
    for _ in 1..LEASES {
        leases.push(one.lease(1).expect("it is leased"));
    }
    let free_before = free(&mut one);
    assert_eq!(one.lease(1).map(|_| ()), Err(Error::NoLease));
    assert_eq!(free(&mut one), free_before);
    put(&mut one, 1, 1, 10);
    gone(&machine, dies);
    assert!(one.lease(1).is_ok());
    assert_eq!(one.lease(1).map(|_| ()), Err(Error::NoLease));
    one.end_lease(leases.remove(5)).expect("it ends");
    assert!(one.lease(1).is_ok());
}

/// A sync fails and the session is recovered with a process attached that is filling an extent: it goes on filling, and
/// nothing the recovery lays out, or anyone after it, is given the extent until it lets go. A process that is gone has its
/// lease ended by the recovery.
#[test]
fn a_recovery_with_processes_attached_spares_what_the_living_are_filling() {
    for at_the_end in [false, true] {
        let machine = Machine::new();
        machine.sync_as(Syncing::AsLinux);
        let mut one = made(&machine);
        let mut fills = joined(&machine);
        let mut dies = joined(&machine);
        for round in 0..3 {
            for n in 0..40 {
                put(&mut one, n, round, 900);
            }
            one.checkpoint().expect("a checkpoint");
        }
        let lease = fills.lease(if at_the_end { 90 } else { 2 }).expect("it is leased");
        let lost = dies.lease(5).expect("it is leased");
        fills.fill(&lease, 0, &filled(&lease, 3)).expect("it is filled");
        for n in 0..40 {
            put(&mut one, n, 5, 900);
        }
        gone(&machine, dies);
        machine.refuse_next_sync(Name::Segment(one.journal().tail().segment));
        assert_eq!(one.sync(), Err(Error::Poisoned));
        one.recover().expect("it recovers");
        let leases: Vec<_> = one.lock_file().leases().map(|(_, _, extent)| extent).collect();
        assert_eq!(leases, [(lease.first().get(), lease.pages())], "{lost:?} is its process's");
        // Expired, and still writing.
        fills.fill(&lease, 0, &filled(&lease, 4)).expect("it is filled");
        assert_eq!(fills.lease(1).map(|_| ()), Err(Error::Expired));
        for round in 0..4 {
            for n in 0..40 {
                put(&mut one, n, 20 + round, 2000);
            }
            one.checkpoint().expect("a checkpoint");
        }
        fills.fill(&lease, 1, &vec![4; PAGE as usize]).expect("it is filled");
        assert!(holds(&machine, &lease, 4), "{lease:?}");
        for n in 0..40 {
            let row = one.tree().get(At::Newest, b"t", &[n]).expect("it is read");
            assert_eq!(row, Some(vec![23; 2000]), "{n}");
        }
        fills.end_lease(lease).expect("it lets go");
        assert_eq!(one.lock_file().leases().count(), 0);
    }
}

/// A fill's sync that fails ends the session, as any of the data file does.
#[test]
fn a_fill_s_sync_that_fails_ends_the_session() {
    let machine = Machine::new();
    let mut one = made(&machine);
    put(&mut one, 0, 1, 10);
    let lease = one.lease(2).expect("it is leased");
    one.fill(&lease, 0, &filled(&lease, 1)).expect("it is filled");
    // From its second page on, the rest of which is zeros.
    one.fill(&lease, 1, &[5; 10]).expect("it is filled");
    let data = machine.bytes(Name::Data).expect("it is there");
    let at = (lease.first().get() * PAGE) as usize;
    let mut wanted = vec![1; PAGE as usize];
    wanted.extend([5; 10]);
    wanted.resize(2 * PAGE as usize, 0);
    assert!(data[at..at + 2 * PAGE as usize] == wanted);
    machine.refuse_next_sync(Name::Data);
    assert_eq!(one.sync_fills(), Err(Error::Poisoned));
    assert!(one.lock_file().generation().poisoned);
    assert_eq!(one.lease(1).map(|_| ()), Err(Error::Poisoned));
    one.end_lease(lease).expect("it lets go");
}

/// A process dies at every call of leasing, and of ending a lease: the next goes on, no commit is given an extent a living
/// process fills, and once the dead one's lease is cleared every page before the end is somebody's or free.
#[test]
fn a_process_that_dies_leasing_or_letting_go_leaves_nothing_held() {
    for ends in [false, true] {
        for call in 0.. {
            let machine = Machine::new();
            let process = between::process(&machine);
            let me = process.me();
            let mut hold = Hold::make(process, PAGE as u32, WHICH, LEAST, 1).expect("it is made");
            for n in 0..20 {
                put(&mut hold, n, 1, 900);
            }
            let mut other = joined(&machine);
            let kept = other.lease(3).expect("it is leased");
            other.fill(&kept, 0, &filled(&kept, 8)).expect("it is filled");
            let held = ends.then(|| hold.lease(6).expect("it is leased"));
            let on = machine.clone();
            let died: Rc<RefCell<bool>> = Rc::default();
            let noted = Rc::clone(&died);
            let answered = catch_unwind(AssertUnwindSafe(|| {
                between::between(
                    me,
                    call,
                    move || {
                        on.kill(me);
                        *noted.borrow_mut() = true;
                        std::panic::resume_unwind(Box::new("it died"));
                    },
                    || match held {
                        Some(lease) => hold.end_lease(lease).expect("it ends"),
                        None => drop(hold.lease(6).expect("it is leased")),
                    },
                )
            }));
            if !*died.borrow() {
                assert_eq!(answered.ok(), Some(false));
                break;
            }
            std::mem::forget(hold);
            for (lock, of) in machine.held_by_the_dead() {
                machine.let_go(lock, of);
            }
            for n in 0..20 {
                put(&mut other, n, 2, 9000);
            }
            let mine = other.lease(6).expect("it is leased");
            let leases: Vec<_> = other.lock_file().leases().collect();
            assert_eq!(leases.len(), 2, "call {call}: {leases:?}");
            put(&mut other, 0, 3, 10);
            assert!(holds(&machine, &kept, 8), "call {call}");
            let (end, free) = (mine.first().get() + 6, free(&mut other));
            assert!(
                free.iter().any(|(first, pages)| *first <= mine.first().get() && end <= first + pages),
                "call {call}"
            );
            assert!(other.system().lock(Lock::Writer, How::Exclusive, false).expect("it is asked"), "call {call}");
            other.system().unlock(Lock::Writer).expect("it is let go");
        }
    }
}

/// A writer dies at every call of a commit, and one that knew of no lease mends what it left: what another has leased and
/// filled, in what is free and past the end, is spared by the mending as by any commit.
#[test]
fn what_is_leased_is_spared_by_a_mending() {
    let mut mended = 0;
    for call in 0.. {
        let machine = Machine::new();
        let process = between::process(&machine);
        let me = process.me();
        let mut dies = Hold::make(process, PAGE as u32, WHICH, LEAST, 1).expect("it is made");
        for round in 0..3 {
            for n in 0..20 {
                put(&mut dies, n, round, 900);
            }
        }
        let mut mends = joined(&machine);
        mends.catch_up().expect("it follows");
        let mut fills = joined(&machine);
        let leases: Vec<Lease> = [1, 2, 1, 1, 60].map(|pages| fills.lease(pages).expect("it is leased")).into();
        for lease in &leases {
            fills.fill(lease, 0, &filled(lease, 8)).expect("it is filled");
        }
        let on = machine.clone();
        let died: Rc<RefCell<bool>> = Rc::default();
        let noted = Rc::clone(&died);
        let _ = catch_unwind(AssertUnwindSafe(|| {
            between::between(
                me,
                call,
                move || {
                    on.kill(me);
                    *noted.borrow_mut() = true;
                    std::panic::resume_unwind(Box::new("it died"));
                },
                || {
                    put(&mut dies, 1, 99, 20_000);
                },
            )
        }));
        if !*died.borrow() {
            break;
        }
        std::mem::forget(dies);
        for (lock, of) in machine.held_by_the_dead() {
            machine.let_go(lock, of);
        }
        let before = mends.lock_file().committed();
        let in_progress = mends.lock_file().state().in_progress;
        mends.catch_up().expect("it mends");
        mended += u32::from(in_progress && mends.lock_file().committed() > before);
        for lease in &leases {
            assert!(holds(&machine, lease, 8), "call {call}: {lease:?}");
        }
        let row = mends.tree().get(At::Newest, b"t", &[1]).expect("it is read").expect("it is there");
        assert!(row == vec![99; 20_000] || row == vec![2; 900], "call {call}");
    }
    assert!(mended > 5, "{mended}");
}

/// What waited in the checkpoint a recovery starts from is free by the newest commit, and is leased and filled. The
/// recovery with its process attached releases it as it replays, and gives it to no commit all the same.
#[test]
fn what_a_replay_releases_and_is_leased_is_given_to_nothing() {
    let mut waited = 0;
    for after in [1, 5, 20] {
        let machine = Machine::new();
        machine.sync_as(Syncing::AsLinux);
        let mut one = made(&machine);
        let mut fills = joined(&machine);
        for round in 0..4 {
            for n in 0..40 {
                put(&mut one, n, round, 900);
            }
            one.checkpoint().expect("a checkpoint");
        }
        // What the commits up to the checkpoint before the newest stopped using waits by the newest, and is free after.
        let waits: Vec<(u64, u64)> = one.tree().space().queued().map(|(_, extent)| extent).collect();
        put(&mut one, 0, 8, 900);
        let mut leases = Vec::new();
        for _ in 0..20 {
            let lease = fills.lease(1).expect("it is leased");
            let at = lease.first().get();
            waited += u32::from(waits.iter().any(|(first, pages)| *first <= at && at < first + pages));
            fills.fill(&lease, 0, &filled(&lease, 3)).expect("it is filled");
            leases.push(lease);
        }
        for n in 0..after {
            put(&mut one, n, 9, 900);
        }
        machine.refuse_next_sync(Name::Segment(one.journal().tail().segment));
        assert_eq!(one.sync(), Err(Error::Poisoned));
        one.recover().expect("it recovers");
        for lease in &leases {
            assert!(holds(&machine, lease, 3), "after {after}: {lease:?}");
        }
    }
    assert!(waited > 10, "{waited}");
}
