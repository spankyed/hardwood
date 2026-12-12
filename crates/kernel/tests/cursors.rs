//! What a checkpoint's trim keeps of the journal for the feed's cursors, to the segment.

use std::cell::Cell;

use hardwood_format::journal::Kind;
use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Error, Hold};
use hardwood_kernel::journal::{Journal, LEAST, SEGMENT};
use hardwood_kernel::system::{Lock, System};
use hardwood_kernel::tree::{self, At};
use hardwood_sim::machine::{Machine, Process};

use crate::hooked::{Call, Hooked};

const WHICH: [u8; 16] = *b"a database's own";

fn made() -> (Machine, Hold<Process>) {
    let machine = Machine::new();
    let hold = Hold::make(machine.process(), 4096, WHICH, LEAST, 1).expect("it is made");
    (machine, hold)
}

/// A commit of a segment of its own, or near it.
fn large<S: System>(hold: &mut Hold<S>, n: u8) -> Seq {
    hold.transact(|db| db.put(b"t", &[n], &[n; 600 << 10]).map(|_| ())).expect("it is committed").0
}

/// Two checkpoints with a commit between, the second of which trims.
fn trims<S: System>(hold: &mut Hold<S>) {
    hold.checkpoint().expect("it is taken");
    hold.transact(|db| db.put(b"u", b"k", b"v").map(|_| ())).expect("it is committed");
    hold.checkpoint().expect("it is taken");
}

/// The segment a commit's record is in.
fn segment_of(machine: &Machine, of: Seq) -> u64 {
    let mut process = machine.process();
    let mut journal = Journal::open(&mut process, WHICH, LEAST).expect("it is found");
    let mut reading = journal.read();
    while let Some((place, record)) = reading.next(&mut process).expect("it is read") {
        if matches!(record.kind, Kind::Commit { seq, .. } if seq == of) {
            return place.segment;
        }
    }
    panic!("{of:?} is not in the journal");
}

fn first_kept(machine: &Machine) -> u64 {
    machine.process().segments().expect("listed")[0]
}

/// Of two consumers the one further behind is kept for, whichever registered first.
#[test]
fn the_journal_is_kept_for_the_oldest_cursor() {
    for behind_first in [true, false] {
        let (machine, mut hold) = made();
        let commits: Vec<Seq> = (0..6).map(|n| large(&mut hold, n)).collect();
        let mut named = [(b"one", commits[1]), (b"two", commits[4])];
        if !behind_first {
            named = [(b"one", commits[4]), (b"two", commits[1])];
        }
        for (name, seq) in named {
            hold.transact(|db| db.advance(name, None, seq)).expect("it is committed");
        }
        let kept = segment_of(&machine, commits[1]);
        trims(&mut hold);
        assert_eq!(first_kept(&machine), kept, "behind first {behind_first}");
        let changes = hold.changes(commits[1]).expect("read").expect("they are there");
        assert_eq!(changes[0].0, commits[2]);
    }
}

/// It is kept from the segment the commit at the cursor ends in, and not from where that commit begins.
#[test]
fn the_commit_at_the_cursor_is_not_itself_kept() {
    let (machine, mut hold) = made();
    large(&mut hold, 0);
    // The commit that moves the cursor is of several records, over as many segments.
    let (cursor, ()) = hold
        .transact(|db| {
            for n in 10..14u8 {
                db.put(b"t", &[n], &[n; 600 << 10])?;
            }
            let seq = db.seq(At::Writing)?;
            db.advance(b"projection", None, seq)
        })
        .expect("it is committed");
    large(&mut hold, 1);
    let ends = segment_of(&machine, cursor);
    assert!(ends > first_kept(&machine) + 2, "it is over several segments");
    trims(&mut hold);
    assert_eq!(first_kept(&machine), ends);
    assert_eq!(hold.changes(cursor).expect("read").expect("they are there").len(), 2);
}

/// Past the cap it is kept the cap's segments behind the tail, to the segment.
#[test]
fn a_cursor_past_the_cap_is_kept_for_to_the_cap_and_no_further() {
    for cap in [3, 4, 6] {
        let (machine, mut hold) = made();
        hold.set_feed_cap(cap);
        let seq = large(&mut hold, 0);
        hold.transact(|db| db.advance(b"projection", None, seq)).expect("it is committed");
        for n in 1..12u8 {
            large(&mut hold, n);
        }
        trims(&mut hold);
        let tail = hold.lock_file().words(hold.lock_file().state().in_use).tail.segment;
        let (_, previous) = hold.lock_file().checkpoint_places();
        assert!(previous.segment > tail - cap, "the checkpoints keep less than the cap does");
        assert_eq!(first_kept(&machine), tail - cap, "cap {cap}");
    }
}

/// A process counts a database's journal by its segments' own lengths, whatever size it makes its own (W22). One
/// given the door's 16 MiB, over 8 segments of the least behind a cursor, is due no checkpoint for them and keeps
/// them for the cursor, where counted at its own size they were 128 MiB, past the bound and the feed's cap. One given
/// the least, writing on from 16 MiB of a segment of the door's into segments of its own, is due one, where counted
/// at its own size they were 2 MiB.
#[test]
fn a_process_counts_the_journal_by_its_segments_own_lengths() {
    let (machine, mut hold) = made();
    let seq = large(&mut hold, 0);
    hold.transact(|db| db.advance(b"projection", None, seq)).expect("it is committed");
    for n in 1..9u8 {
        large(&mut hold, n);
    }
    let mut door = Hold::join(machine.process(), WHICH, SEGMENT, 1).expect("it joins");
    door.transact(|db| db.put(b"u", b"k", b"v").map(|_| ())).expect("it is committed");
    let tail = door.lock_file().words(door.lock_file().state().in_use).tail.segment;
    assert!(tail >= 8, "a segment of the least a commit: {tail}");
    assert!(!door.wants_checkpoint(), "some 5 MiB of journal is not past the bound");
    trims(&mut door);
    assert_eq!(first_kept(&machine), segment_of(&machine, seq), "kept for the cursor, well within 64 MiB");
    // The door's segments, and a process given the least writing on past the first.
    let machine = Machine::new();
    let mut door = Hold::make(machine.process(), 4096, WHICH, SEGMENT, 1).expect("it is made");
    for n in 0..26u8 {
        large(&mut door, n);
    }
    let mut least = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
    for n in 26..30u8 {
        large(&mut least, n);
    }
    let tail = least.lock_file().words(least.lock_file().state().in_use).tail.segment;
    assert!(tail >= 2, "past the door's segment, into the least's: {tail}");
    assert!(least.wants_checkpoint(), "some 18 MiB of journal is past the bound");
}

/// A cursor another process registers as a checkpoint is under way, up to when it takes the lock to trim, is kept
/// for: the trim is of the cursors the newest commit holds.
#[test]
fn a_cursor_registered_as_a_checkpoint_is_under_way_is_kept_for() {
    // The writer lock is asked for by each of a checkpoint's steps but its sync, which notes without it what this
    // process vouches for; then by the trim, and last to give back what is free: here none is free as many pages
    // together as are given back, so nothing is leased, and no sixth turn ends it but a vouch's.
    let mut kept_for = 0;
    for step in 1..=4 {
        let (machine, mut other) = made();
        let commits: Vec<Seq> = (0..6).map(|n| large(&mut other, n)).collect();
        let early = commits[1];
        let asked = Cell::new(0);
        let counting = Cell::new(false);
        let hooked = Hooked::new(machine.process(), |call| {
            if matches!(call, Call::Locking(Lock::Writer, _)) && counting.get() {
                asked.set(asked.get() + 1);
                if asked.get() == step {
                    other.transact(|db| db.advance(b"late", None, early)).expect("it is committed");
                }
            }
        });
        let mut hold = Hold::join(hooked, WHICH, LEAST, 1).expect("it is joined");
        hold.checkpoint().expect("it is taken");
        large(&mut hold, 9);
        counting.set(true);
        let vouched = hold.vouched();
        hold.checkpoint().expect("it is taken");
        counting.set(false);
        // A commit made as the record is to be appended is made durable by the record's sync, and no record carries
        // that: the next letting go of the lock vouches for it, a sixth take (D2c). One made before is noted by the data
        // file's sync and carried by the record; one made after is not yet durable.
        let vouched = hold.vouched() - vouched;
        assert_eq!(vouched, u64::from(step == 2), "step {step}");
        assert_eq!(
            asked.get(),
            5 + vouched,
            "a checkpoint asks for the writer lock at each of its steps, and to vouch"
        );
        let changes = hold.changes(early).expect("read");
        assert!(changes.is_some(), "registered at step {step}");
        kept_for += 1;
    }
    assert_eq!(kept_for, 4);
}

/// With a consumer behind what is kept and the journal beginning inside a commit, what is left of that commit's
/// parts is kept for nobody, and another consumer's commits are kept for it all the same.
#[test]
fn what_is_left_of_a_commit_the_journal_begins_inside_is_not_kept() {
    let (machine, mut hold) = made();
    let behind = large(&mut hold, 0);
    hold.transact(|db| db.advance(b"behind", None, behind)).expect("it is committed");
    let (cut, ()) = hold
        .transact(|db| {
            for n in 10..18u8 {
                db.put(b"t", &[n], &[n; 600 << 10])?;
            }
            Ok(())
        })
        .expect("it is committed");
    let ends = segment_of(&machine, cut);
    large(&mut hold, 1);
    // The cap falls among the segments of the commit's parts.
    let tail = |hold: &Hold<Process>| hold.lock_file().words(hold.lock_file().state().in_use).tail.segment;
    hold.set_feed_cap(tail(&hold) - ends + 3);
    trims(&mut hold);
    let begins = first_kept(&machine);
    assert!(begins < ends && hold.changes(behind).expect("read").is_none(), "it begins inside: {begins}, {ends}");
    // A consumer at that commit, and the cap out of the way: what it needs, and no more.
    hold.set_feed_cap(1000);
    hold.transact(|db| db.advance(b"other", None, cut)).expect("it is committed");
    large(&mut hold, 2);
    trims(&mut hold);
    assert_eq!(first_kept(&machine), ends);
    assert!(hold.changes(cut).expect("read").is_some(), "the other's are there");
}

/// A cursor ended is kept for no longer: the journal is kept from the oldest cursor left, and the commits after the
/// ended one are no longer all there.
#[test]
fn an_ended_cursor_is_kept_for_no_longer() {
    let (machine, mut hold) = made();
    let commits: Vec<Seq> = (0..6).map(|n| large(&mut hold, n)).collect();
    for (name, seq) in [(b"one", commits[1]), (b"two", commits[4])] {
        hold.transact(|db| db.advance(name, None, seq)).expect("it is committed");
    }
    hold.transact(|db| db.end_cursor(b"one", commits[1])).expect("it is committed");
    let kept = segment_of(&machine, commits[4]);
    trims(&mut hold);
    assert_eq!(first_kept(&machine), kept);
    assert_eq!(hold.changes(commits[1]).expect("read"), None);
}

/// An end is moved from where its consumer read the cursor, as an advance is: from anywhere else, or where there is
/// no cursor, it is refused and nothing changes; once ended, a consumer of the name begins again with none.
#[test]
fn an_end_from_where_the_cursor_is_not_is_refused() {
    let (_machine, mut hold) = made();
    let commits: Vec<Seq> = (0..3).map(|n| large(&mut hold, n)).collect();
    hold.transact(|db| db.advance(b"one", None, commits[1])).expect("it is committed");
    let moved = || Err(Error::Tree(tree::Error::CursorMoved));
    for (name, after) in [(b"one", commits[0]), (b"one", commits[2]), (b"two", commits[1])] {
        assert_eq!(hold.transact(|db| db.end_cursor(name, after)).map(|_| ()), moved());
    }
    let cursors = |hold: &mut Hold<Process>| hold.transact(|db| db.cursors(At::Writing)).expect("read").1;
    assert_eq!(cursors(&mut hold), vec![(b"one".to_vec(), commits[1])]);
    hold.transact(|db| db.end_cursor(b"one", commits[1])).expect("it is committed");
    assert_eq!(cursors(&mut hold), vec![]);
    assert_eq!(hold.transact(|db| db.end_cursor(b"one", commits[1])).map(|_| ()), moved());
    hold.transact(|db| db.advance(b"one", None, commits[2])).expect("it begins again");
    assert_eq!(cursors(&mut hold), vec![(b"one".to_vec(), commits[2])]);
}
