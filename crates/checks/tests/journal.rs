//! The journal's rules that a seed comes to seldom, each forced: room kept for a seal, which segment is synced
//! first, what a segment made again keeps, and what a process that appended again has to sync.

use hardwood_format::file::Database;
use hardwood_format::journal::{Kind, Op};
use hardwood_format::seq::Seq;
use hardwood_kernel::journal::{Journal, LEAST, Place, SEAL};
use hardwood_kernel::system::{File as _, System};
use hardwood_sim::machine::{Machine, Name, Process};

const WHICH: Database = *b"a journal, held!";
type Held = Journal<<Process as System>::File>;

fn append(journal: &mut Held, process: &mut Process, n: u32, len: usize) -> Place {
    let value = vec![n as u8; len];
    let ops = [Op::Put { tree: b"t", key: b"k", value: &value }];
    let kind = Kind::Commit { seq: Seq::new(1, n), content: [n as u8; 16] };
    journal
        .append(process, kind, 1, Seq::NONE, &ops)
        .unwrap_or_else(|refused| panic!("commit {n} of {len} bytes: {refused:?}"))
}

/// The commits a new opener reads.
fn read(machine: &Machine) -> Vec<u32> {
    let mut process = machine.process();
    let mut journal = Held::open(&mut process, WHICH, LEAST).expect("it is found");
    let mut reading = journal.read();
    let mut commits = Vec::new();
    while let Some((_, record)) = reading.next(&mut process).expect("it is read") {
        if let Kind::Commit { seq, .. } = record.kind {
            commits.push(seq.place());
        }
    }
    commits
}

/// A record that leaves its segment every number of bytes from none to more than a seal, and a record after it:
/// there is always room for the seal, so the one after is appended, and both are read.
#[test]
fn however_much_of_a_segment_a_record_leaves_the_next_is_appended_and_read() {
    // What a record is besides its value.
    let machine = Machine::new();
    let mut process = machine.process();
    let mut journal = Held::make(&mut process, WHICH, LEAST).expect("it is made");
    append(&mut journal, &mut process, 1, 1_000);
    let besides = journal.tail().at - Place::head(0).at - 1_000;
    let (mut kept, mut moved) = (0, 0);
    for left in 0..=2 * SEAL {
        let machine = Machine::new();
        let mut process = machine.process();
        let mut journal = Held::make(&mut process, WHICH, LEAST).expect("it is made");
        append(&mut journal, &mut process, 1, 600_000);
        let len = LEAST - journal.tail().at - left - besides;
        let second = append(&mut journal, &mut process, 2, usize::try_from(len).expect("it fits"));
        append(&mut journal, &mut process, 3, 1);
        append(&mut journal, &mut process, 4, 700_000);
        assert_eq!(read(&machine), [1, 2, 3, 4], "{left} bytes left");
        match second.segment {
            0 => kept += 1,
            _ => moved += 1,
        }
    }
    // A record moves on only where it would leave less than a seal's room.
    assert_eq!((moved, kept), (SEAL, SEAL + 1));
}

/// The oldest segment is synced first, so that what is on the medium is never a record without one before it: where
/// that sync is refused, the next segment's records are not on the medium.
#[test]
fn the_oldest_segment_is_synced_first() {
    let machine = Machine::new();
    let mut process = machine.process();
    let mut journal = Held::make(&mut process, WHICH, LEAST).expect("it is made");
    for n in 1..=3 {
        append(&mut journal, &mut process, n, 600_000);
    }
    assert!(journal.tail().segment >= 1);
    let head = usize::try_from(Place::head(1).at).expect("it fits");
    machine.refuse_next_sync(Name::Segment(0));
    assert!(journal.sync().is_err());
    let synced = machine.synced(Name::Segment(1)).expect("it is there");
    assert!(synced[head..].iter().all(|byte| *byte == 0), "the second segment was synced, and the first was not");
    journal.sync().expect("it is synced");
    let synced = machine.synced(Name::Segment(1)).expect("it is there");
    assert!(synced[head..].iter().any(|byte| *byte != 0));
}

/// A segment whose making was cut short by a process whose segments are larger is made again by one whose are
/// smaller, and is no shorter for it.
#[test]
fn a_segment_left_longer_is_made_again_and_kept_as_long() {
    let machine = Machine::new();
    let mut process = machine.process();
    let mut journal = Held::make(&mut process, WHICH, LEAST).expect("it is made");
    let mut cut = process.segment(1, true).expect("it answers").expect("it is made");
    cut.grow(2 * LEAST).expect("it is grown");
    for n in 1..=3 {
        append(&mut journal, &mut process, n, 600_000);
    }
    assert_eq!(machine.bytes(Name::Segment(1)).expect("it is there").len() as u64, 2 * LEAST);
    assert_eq!(read(&machine), [1, 2, 3]);
}

/// A segment is made ready once: asked again before it is used, it is as it was made, its header not written over,
/// which a sync of it refused would show.
#[test]
fn a_segment_made_ready_is_not_made_again() {
    let machine = Machine::new();
    let mut process = machine.process();
    let mut journal = Held::make(&mut process, WHICH, LEAST).expect("it is made");
    journal.ready(&mut process).expect("it is made");
    machine.refuse_next_sync(Name::Segment(1));
    journal.ready(&mut process).expect("it is ready already");
}

/// What a process appends again is its own to sync, as what it appends is.
#[test]
fn what_is_appended_again_is_synced_by_the_next_sync() {
    let machine = Machine::new();
    let mut process = machine.process();
    let mut journal = Held::make(&mut process, WHICH, LEAST).expect("it is made");
    let from = append(&mut journal, &mut process, 1, 10);
    let (to, chain) = (journal.tail(), journal.chain());
    let mut other = machine.process();
    let mut second = Held::open(&mut other, WHICH, LEAST).expect("it is found");
    second.at(to, chain);
    second.append_again(&mut other, from, to, Seq::NONE).expect("it is appended again");
    second.sync().expect("it is synced");
    let synced = machine.synced(Name::Segment(0)).expect("it is there");
    let at = usize::try_from(from.at).expect("it fits");
    assert!(synced[at..at + 4] != [0; 4], "it is not on the medium");
}

/// A segment trimmed before it was synced is not one the next sync goes to.
#[test]
fn a_segment_deleted_is_no_longer_to_be_synced() {
    let machine = Machine::new();
    let mut process = machine.process();
    let mut journal = Held::make(&mut process, WHICH, LEAST).expect("it is made");
    for n in 1..=3 {
        append(&mut journal, &mut process, n, 600_000);
    }
    let tail = journal.tail().segment;
    journal.trim(&mut process, tail).expect("it is trimmed");
    journal.sync().expect("what is left is synced");
    assert!(!machine.names().contains(&Name::Segment(0)));
}
