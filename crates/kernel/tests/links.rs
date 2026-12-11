//! A value filled into a leased extent and linked to a key: read where it lies, the tree's from the commit that links it,
//! and the lease's until then, through a replay, a mending and a recovery with processes attached.

use crate::between;

use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use hardwood_format::journal::{Kind, Op};
use hardwood_format::leaf::Spill;
use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Error, Hold, Lease};
use hardwood_kernel::journal::{Journal, LEAST};
use hardwood_kernel::system::System;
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

/// A value of `len` bytes no other has.
fn value(n: u8, len: usize) -> Vec<u8> {
    (0..len).map(|at| (at % 241) as u8 ^ n.wrapping_mul(29)).collect()
}

/// Lease, fill and seal a value of `len` bytes.
fn staged(hold: &mut Hold<Process>, n: u8, len: usize) -> (Lease, Spill) {
    let lease = hold.lease((len as u64).div_ceil(PAGE)).expect("it is leased");
    hold.fill(&lease, 0, &value(n, len)).expect("it is filled");
    let spill = hold.sealed(&lease, len as u64).expect("it is sealed");
    (lease, spill)
}

fn link(hold: &mut Hold<Process>, key: &[u8], spill: Spill) -> Result<Seq, Error> {
    hold.transact(|db| db.link(b"v", key, spill).map(|_| ())).map(|(seq, ())| seq)
}

fn read(hold: &mut Hold<Process>, key: &[u8]) -> Option<Vec<u8>> {
    hold.catch_up().expect("it follows");
    hold.tree().get(At::Newest, b"v", key).expect("it is read")
}

fn free(hold: &mut Hold<Process>) -> Vec<(u64, u64)> {
    hold.catch_up().expect("it follows");
    hold.tree().space().free_and_out()
}

fn within(free: &[(u64, u64)], spill: &Spill) -> bool {
    let (first, end) = (spill.page.get(), spill.page.get() + spill.len.div_ceil(PAGE));
    free.iter().any(|(at, pages)| *at < end && first < at + pages)
}

fn closed(machine: &Machine, hold: Hold<Process>) {
    let mut hold = hold;
    let me = hold.system().me();
    drop(hold);
    machine.kill(me);
    for (lock, of) in machine.held_by_the_dead() {
        machine.let_go(lock, of);
    }
}

/// A value is linked in a commit whose record names where it lies: it reads as it was filled, by another process too, it
/// is no longer free or leased, and after the database is opened again it is there. Of a few pages, or of more than a
/// megabyte and not a whole number of them.
#[test]
fn a_linked_value_reads_as_it_was_filled_and_is_the_tree_s() {
    for len in [1025, 4097, 40_000, 300_000, (1 << 20) + 5000] {
        let machine = Machine::new();
        let mut one = made(&machine);
        let mut two = joined(&machine);
        for n in 0..40 {
            put(&mut one, n, 1, 900);
        }
        let (lease, spill) = staged(&mut one, 1, len);
        assert_eq!(spill.page, lease.first());
        let seq = link(&mut one, b"k", spill).expect("it is linked");
        assert_eq!(one.lock_file().leases().count(), 0, "its lease ends with its link");
        assert_eq!(read(&mut two, b"k"), Some(value(1, len)));
        for n in 0..40 {
            put(&mut two, n, 2, 900);
        }
        assert!(!within(&free(&mut two), &spill), "{len}");
        // Its record names where it lies, and its bytes are in no record.
        let mut process = machine.process();
        let mut journal = Journal::open(&mut process, WHICH, LEAST).expect("it is found");
        let mut reading = journal.read();
        let mut named = None;
        while let Some((_, record)) = reading.next(&mut process).expect("it is read") {
            if matches!(record.kind, Kind::Commit { seq: at, .. } if at == seq) {
                named = record.ops().find_map(|op| match op {
                    Op::Link { key: b"k", value, .. } => Some(value),
                    _ => None,
                });
                assert!(record.bytes() < 200, "{len}: {} bytes", record.bytes());
            }
        }
        assert_eq!(named, Some(spill));
        two.checkpoint().expect("a checkpoint");
        closed(&machine, one);
        closed(&machine, two);
        machine.restart(0);
        let mut again = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
        assert_eq!(read(&mut again, b"k"), Some(value(1, len)), "{len}");
    }
}

/// What is not leased, or is another's, or was linked already, is not linked; nor is a value a cell could hold. The write is
/// refused, and nothing is committed.
#[test]
fn only_what_this_process_leased_is_linked() {
    let machine = Machine::new();
    let mut one = made(&machine);
    let mut two = joined(&machine);
    put(&mut one, 0, 1, 10);
    let (_, mine) = staged(&mut one, 1, 9_000);
    let (_, theirs) = staged(&mut two, 2, 9_000);
    let before = one.lock_file().committed();
    assert_eq!(link(&mut one, b"a", theirs), Err(Error::NotLeased));
    let nowhere = Spill { page: hardwood_format::PageNumber::new(2).expect("a page"), ..mine };
    assert_eq!(link(&mut one, b"a", nowhere), Err(Error::NotLeased));
    let twice = one.transact(|db| {
        db.link(b"v", b"a", mine)?;
        db.link(b"v", b"b", mine).map(|_| ())
    });
    assert_eq!(twice.map(|_| ()), Err(Error::NotLeased));
    let short = Spill { len: 1000, ..mine };
    assert!(matches!(link(&mut one, b"a", short), Err(Error::Tree(_))));
    assert_eq!(one.lock_file().committed(), before);
    assert_eq!(read(&mut one, b"a"), None);
    link(&mut one, b"a", mine).expect("it is linked");
    assert_eq!(link(&mut one, b"b", mine), Err(Error::NotLeased));
    link(&mut two, b"b", theirs).expect("it is linked");
    assert_eq!(read(&mut one, b"b"), Some(value(2, 9_000)));
}

/// Values are linked into what was free and past the end, with commits before and after each that take pages; every
/// process dies and the journal is replayed. A commit replayed before a link is given none of what it names.
#[test]
fn a_replay_gives_no_commit_what_a_link_ahead_names() {
    for power in [false, true] {
        let machine = Machine::new();
        let mut one = made(&machine);
        for n in 0..60 {
            put(&mut one, n, 1, 900);
        }
        one.checkpoint().expect("a checkpoint");
        // What these free is free once two checkpoints are past them, where the leases go.
        for n in 0..60 {
            put(&mut one, n, 2, 900);
        }
        for round in 0..2 {
            put(&mut one, 70 + round, 2, 900);
            one.checkpoint().expect("a checkpoint");
        }
        put(&mut one, 80, 2, 900);
        let (mut linked, mut low) = (Vec::new(), 0);
        for round in 0..6_u8 {
            one.catch_up().expect("it follows");
            let end = one.tree().store().end();
            let (_, spill) = staged(&mut one, round, 1025 + usize::from(round) * 1500);
            low += usize::from(spill.page.get() < end);
            for n in 0..20 {
                put(&mut one, n, 3 + round, 900);
            }
            link(&mut one, &[round], spill).expect("it is linked");
            linked.push(spill);
            for n in 20..40 {
                put(&mut one, n, 3 + round, 900);
            }
        }
        one.sync().expect("it is synced");
        closed(&machine, one);
        if power {
            machine.restart(1);
        }
        let mut again = Hold::open(machine.process(), WHICH, LEAST).expect("it is replayed");
        for (round, spill) in linked.iter().enumerate() {
            let len = spill.len as usize;
            assert_eq!(read(&mut again, &[round as u8]), Some(value(round as u8, len)), "power {power}, {round}");
            assert!(!within(&free(&mut again), spill));
        }
        assert!(low > 1 && low < linked.len(), "{low} linked where it was free, of {}", linked.len());
    }
}

/// A writer dies at every call of a commit that links, and another goes on: the value is linked, whole, or it is not, and
/// once the dead writer's lease is ended what it leased is free.
#[test]
fn a_writer_that_dies_linking_leaves_the_value_linked_or_free() {
    let (mut made_it, mut not) = (0, 0);
    for call in 0.. {
        let machine = Machine::new();
        let process = between::process(&machine);
        let me = process.me();
        let mut dies = Hold::make(process, PAGE as u32, WHICH, LEAST, 1).expect("it is made");
        for n in 0..30 {
            put(&mut dies, n, 1, 900);
        }
        let mut other = joined(&machine);
        other.catch_up().expect("it follows");
        let (_, spill) = staged(&mut dies, 7, 20_000);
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
                    link(&mut dies, b"k", spill).expect("it is linked");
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
        for n in 0..30 {
            put(&mut other, n, 2, 900);
        }
        match read(&mut other, b"k") {
            Some(found) => {
                assert_eq!(found, value(7, 20_000), "call {call}");
                made_it += 1;
            }
            None => not += 1,
        }
        // The dead writer's lease ended by the next to lease, what was not linked is free.
        let mine = other.lease(1).expect("it is leased");
        other.end_lease(mine).expect("it ends");
        put(&mut other, 0, 3, 10);
        assert_eq!(within(&free(&mut other), &spill), read(&mut other, b"k").is_none(), "call {call}");
    }
    assert!(made_it > 3 && not > 3, "{made_it} made, {not} not");
}

/// A sync fails after values are linked and the session is recovered with their writers attached: what was linked and is
/// in what the recovery read is there, and what a writer still fills is spared.
#[test]
fn a_recovery_with_the_attached_keeps_what_was_linked() {
    let machine = Machine::new();
    machine.sync_as(Syncing::AsLinux);
    let mut one = made(&machine);
    let mut fills = joined(&machine);
    for round in 0..3 {
        for n in 0..40 {
            put(&mut one, n, round, 900);
        }
        one.checkpoint().expect("a checkpoint");
    }
    let (_, spill) = staged(&mut fills, 1, 30_000);
    link(&mut fills, b"k", spill).expect("it is linked");
    fills.sync().expect("it is synced");
    let (still, _) = staged(&mut fills, 2, 9_000);
    for n in 0..40 {
        put(&mut one, n, 9, 900);
    }
    machine.refuse_next_sync(Name::Segment(one.journal().tail().segment));
    assert_eq!(one.sync(), Err(Error::Poisoned));
    one.recover().expect("it recovers");
    assert_eq!(read(&mut one, b"k"), Some(value(1, 30_000)));
    for n in 0..40 {
        put(&mut one, n, 10, 2000);
    }
    let leased = (still.first().get(), still.pages());
    assert!(one.lock_file().leases().any(|(_, _, extent)| extent == leased));
    assert_eq!(read(&mut one, b"k"), Some(value(1, 30_000)));
}

/// A linked value put again, or taken away, is free once nothing holds the commit that stopped using it.
#[test]
fn a_linked_value_put_again_is_free_in_its_turn() {
    let machine = Machine::new();
    let mut one = made(&machine);
    put(&mut one, 0, 1, 10);
    let (_, spill) = staged(&mut one, 1, 40_000);
    link(&mut one, b"k", spill).expect("it is linked");
    one.transact(|db| db.put(b"v", b"k", b"short").map(|_| ())).expect("it is committed");
    assert!(!within(&free(&mut one), &spill));
    put(&mut one, 1, 2, 10);
    assert!(within(&free(&mut one), &spill));
}

/// A value sealed short of what was filled into its last page is refused: its pages would not be filled out with zeros
/// past it, as a value's are. Sealed at the end of a page, what was filled past it lies in pages that are not the value's,
/// and it is sealed, linked and read as it was given.
#[test]
fn a_value_sealed_short_of_what_was_filled_into_its_last_page_is_refused() {
    let machine = Machine::new();
    let mut one = made(&machine);
    put(&mut one, 0, 1, 10);
    let lease = one.lease(3).expect("it is leased");
    let filled = vec![0xA5; 3 * PAGE as usize];
    one.fill(&lease, 0, &filled).expect("it is filled");
    let tree = |why| Err(Error::Tree(hardwood_kernel::tree::Error::NotTheTree(why)));
    for short in [3 * PAGE - 1, 2 * PAGE + 1, 2 * PAGE - 1] {
        assert_eq!(one.sealed(&lease, short), tree(hardwood_format::Malformed::Reserved), "{short} bytes");
    }
    // Its last page filled again with the one byte, the rest of it zero, the same length is a value.
    one.fill(&lease, 2, &[0xA5]).expect("it is filled");
    assert!(one.sealed(&lease, 2 * PAGE + 1).is_ok());
    let spill = one.sealed(&lease, 2 * PAGE).expect("it ends at a page's end");
    link(&mut one, b"k", spill).expect("it is linked");
    assert_eq!(read(&mut one, b"k"), Some(filled[..2 * PAGE as usize].to_vec()));
}

/// What is leased past the value linked in it is free once the lease ends with the link, and a value too short for a field
/// the tree keeps a summary of is not linked into it.
#[test]
fn what_is_leased_past_a_value_is_free_and_a_field_is_asked_of_it() {
    let machine = Machine::new();
    let mut one = made(&machine);
    put(&mut one, 0, 1, 10);
    let lease = one.lease(8).expect("it is leased");
    one.fill(&lease, 0, &value(1, 9_000)).expect("it is filled");
    let spill = one.sealed(&lease, 9_000).expect("it is sealed");
    link(&mut one, b"k", spill).expect("it is linked");
    put(&mut one, 1, 2, 10);
    // The commit after takes a page of it, at most.
    let rest = lease.first().get() + 3..lease.first().get() + 8;
    let free = free(&mut one);
    let freed = rest.clone().filter(|page| free.iter().any(|(at, pages)| (*at..at + pages).contains(page))).count();
    assert!(freed >= 4, "{rest:?} of {free:?}");
    assert_eq!(read(&mut one, b"k"), Some(value(1, 9_000)));
    // A field past what the value holds.
    let layout = hardwood_format::catalog::Layout {
        sum: Some(hardwood_format::catalog::Field { at: 9_000, width: 4 }),
        ..Default::default()
    };
    one.transact(|db| db.create_tree(b"summed", layout)).expect("it is made");
    let (_, short) = staged(&mut one, 2, 8_000);
    let refused = one.transact(|db| db.link(b"summed", b"k", short).map(|_| ()));
    assert_eq!(refused.map(|_| ()), Err(Error::Tree(hardwood_kernel::tree::Error::ValueLacksField)));
}

/// A write links a value and then takes it away, puts over it, drops its tree or links another under its key: what it
/// claimed and its commit does not reach is free at once, as nothing ever read it, and done over and over the file does not
/// grow. Kept, or gone back to from a savepoint before the link, it is as it should be.
#[test]
fn what_a_write_links_and_does_not_keep_is_free() {
    for how in 0..6 {
        let machine = Machine::new();
        let mut one = made(&machine);
        put(&mut one, 0, 1, 10);
        let mut lengths = Vec::new();
        for round in 0..20_u8 {
            let (first, spill) = staged(&mut one, round, 9_000);
            let (second, again) = staged(&mut one, round ^ 0x80, 9_000);
            one.transact(|db| {
                let mark = db.savepoint()?;
                db.link(b"v", b"k", spill)?;
                match how {
                    0 => drop(db.delete(b"v", b"k")?),
                    1 => drop(db.put(b"v", b"k", b"short")?),
                    2 => drop(db.drop_tree(b"v")?),
                    3 => drop(db.link(b"v", b"k", again)?),
                    4 => db.rollback(mark)?,
                    _ => drop(db.put(b"v", b"else", b"kept")?),
                }
                // What was not linked is not this process's to keep: its lease ends with the write's others, or here.
                Ok(())
            })
            .expect("it is committed");
            // What was linked ended its lease with it; ending it again ends nothing of another's.
            let other = staged(&mut one, 3, 2_000).0;
            one.end_lease(first).expect("it ends");
            one.end_lease(second).expect("it ends");
            assert_eq!(one.lock_file().leases().count(), 1, "{how}, {round}");
            one.end_lease(other).expect("it ends");
            put(&mut one, 1, round, 10);
            match how {
                3 => assert_eq!(read(&mut one, b"k"), Some(value(round ^ 0x80, 9_000)), "{how}, {round}"),
                5 => assert_eq!(read(&mut one, b"k"), Some(value(round, 9_000)), "{how}, {round}"),
                _ => {}
            }
            lengths.push(machine.bytes(Name::Data).expect("it is there").len() / PAGE as usize);
        }
        // Kept values hold their pages; what was not kept is given out again.
        if how != 5 {
            assert!(lengths[19] <= lengths[4], "{how}: {lengths:?}");
        }
    }
}

/// Values that lie side by side, each in a lease of its own, are linked in one write, the later of the two first:
/// one that ends where the other begins is not over it.
#[test]
fn values_that_lie_side_by_side_are_linked_in_one_write() {
    let machine = Machine::new();
    let mut one = made(&machine);
    let (first, second) = (3 * PAGE as usize, 2 * PAGE as usize + 10);
    let (_, earlier) = staged(&mut one, 1, first);
    let (_, later) = staged(&mut one, 2, second);
    assert_eq!(later.page.get(), earlier.page.get() + 3, "leased one after the other");
    let linked = one.transact(|db| {
        db.link(b"v", b"later", later)?;
        db.link(b"v", b"earlier", earlier).map(|_| ())
    });
    assert!(linked.is_ok(), "{linked:?}");
    assert_eq!(read(&mut one, b"earlier"), Some(value(1, first)));
    assert_eq!(read(&mut one, b"later"), Some(value(2, second)));
}
