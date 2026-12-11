//! A writer that goes idle vouches for what it synced (`docs/track.md`, D2c; `models::idle`): who appends the record
//! that carries the durable number, between processes, and who leaves it to another. The count a reader that writes
//! nothing reads by it is `unlocked.rs`'s.

use hardwood_kernel::commit::Hold;
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::lockfile::{Holder, LockFile};
use hardwood_kernel::system::{How, Lock, System};
use hardwood_sim::machine::{Machine, Process};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;

/// A database with `rows` commits made in it and synced, and the process that made them.
fn made(rows: u32) -> (Machine, Hold<Process>) {
    let machine = Machine::new();
    let mut maker = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    for n in 0..rows {
        maker.transact(|db| db.put(b"t", &n.to_be_bytes(), b"row").map(|_| ())).expect("it is committed");
    }
    maker.sync().expect("it syncs");
    (machine, maker)
}

/// A commit made and not synced is not vouched for as its writer lets the lock go; a sync that then finds the lock
/// held for a write leaves the record to it, and does not wait; and the write, let go of with nothing committed,
/// looks once and appends it. Written before it was read: no record and no wait for the first two, one record for
/// the write's process.
#[test]
fn a_sync_that_finds_a_write_holding_the_lock_leaves_the_record_to_it() {
    let (machine, mut maker) = made(3);
    let mut other = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
    let vouched = maker.vouched();
    maker.transact(|db| db.put(b"t", b"new", b"row").map(|_| ())).expect("it is committed");
    assert_eq!(maker.vouched(), vouched, "a commit not durable is not vouched for");
    other.begin().expect("a write is open");
    let tail = maker.journal().tail();
    maker.sync().expect("it syncs");
    assert_eq!((maker.vouched(), maker.vouched_waits()), (vouched, 0), "left to the write, and not waited for");
    assert_eq!(other.journal().tail(), tail, "nothing appended while the write holds the lock");
    other.give_up().expect("it is given up");
    assert_eq!(other.vouched(), 1, "the write's process vouches as it lets go");
    other.sync().expect("it syncs");
    maker.sync().expect("it syncs");
    assert_eq!((maker.vouched(), other.vouched()), (vouched, 1), "and nobody again");
}

/// A sync that finds the lock held for a vouch waits for it, reading the word again at each wake, and gives up by the
/// clock as the sync lock's waiter does: a holder that never lets go, marked a vouch's. Written before it was read: ten
/// waits of a tenth of a second, a second of the clock, and no record; then, the holder gone, the next sync appends it.
#[test]
fn a_sync_that_finds_a_vouch_holding_the_lock_waits_for_it_and_gives_up_by_the_clock() {
    let (machine, mut maker) = made(3);
    maker.transact(|db| db.put(b"t", b"new", b"row").map(|_| ())).expect("it is committed");
    let mut stopped = machine.process();
    assert_eq!(stopped.lock(Lock::Writer, How::Exclusive, false), Ok(true), "it holds the writer lock and stops");
    let words = stopped.shared(LockFile::<<Process as System>::Shared>::WORDS).expect("it is there");
    assert!(!LockFile::new(words).mark(Holder::Vouch), "nobody waits yet");
    let (vouched, began) = (maker.vouched(), maker.system().now());
    maker.sync().expect("it syncs");
    let took = maker.system().now() - began;
    eprintln!("vouched: behind a vouch that never ends, {} waits and {took} ms", maker.vouched_waits());
    assert_eq!((maker.vouched(), maker.vouched_waits()), (vouched, 10), "it waited, and gave up");
    assert!((1_000..1_100).contains(&took), "{took} ms");
    assert_eq!(stopped.unlock(Lock::Writer), Ok(()));
    maker.sync().expect("it syncs");
    assert_eq!(maker.vouched(), vouched + 1, "the holder gone, it vouches");
}
