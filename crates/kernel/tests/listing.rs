//! A process that stalls between listing the journal's segments and opening them, for as long as another takes to
//! delete every segment it listed.

mod hooked;

use std::cell::Cell;

use hardwood_format::journal::Kind;
use hardwood_format::seq::Seq;
use hardwood_kernel::commit::Hold;
use hardwood_kernel::journal::{self, Journal, LEAST};
use hardwood_kernel::system::System;
use hardwood_kernel::tree::At;
use hardwood_sim::machine::{Machine, Process};

use crate::hooked::{Call, Hooked};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;

/// Commits of a segment each, with checkpoints, until every segment there was is deleted.
fn moves_on(writer: &mut Hold<Process>) {
    let newest = *writer.system().segments().expect("listed").last().expect("there is one");
    for n in 0.. {
        assert!(n < 40, "segment {newest} is never deleted");
        writer.transact(|db| db.put(b"t", &[n], &[n; 600 << 10]).map(|_| ())).expect("it is committed");
        writer.checkpoint().expect("it is taken");
        if writer.system().segments().expect("listed").first().is_some_and(|first| *first > newest) {
            return;
        }
    }
}

/// A join stalled so is not refused: it lists the segments again, and what it joins is the database as it now is.
#[test]
fn a_join_stalled_while_every_segment_it_listed_is_deleted_is_not_refused() {
    for stalls in 1..4 {
        let machine = Machine::new();
        let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        moves_on(&mut writer);
        let left = Cell::new(stalls);
        let stalling = Hooked::new(machine.process(), |call| {
            if call == Call::Listed && left.get() > 0 {
                left.set(left.get() - 1);
                moves_on(&mut writer);
            }
        });
        let mut joined = Hold::join(stalling, WHICH, LEAST, 1).expect("it is joined");
        joined.catch_up().expect("it follows");
        assert!(joined.tree().get(At::Newest, b"t", &[0]).expect("read").is_some());
        joined.transact(|db| db.put(b"t", b"joined", b"v").map(|_| ())).expect("and writes");
        assert_eq!(left.get(), 0, "it stalled {stalls} times");
    }
}

/// A process that stalls so at every listing is refused in the end, and does not list for ever.
#[test]
fn a_journal_never_found_where_it_was_listed_is_refused_in_the_end() {
    let machine = Machine::new();
    let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let listings = Cell::new(0);
    let mut stalling = Hooked::new(machine.process(), |call| {
        if call == Call::Listed {
            listings.set(listings.get() + 1);
            moves_on(&mut writer);
        }
    });
    let found = Journal::open(&mut stalling, WHICH, LEAST).err();
    assert!(matches!(found, Some(journal::Error::Missing(_))), "{found:?}");
    assert!((2..=16).contains(&listings.get()), "{} listings", listings.get());
}

/// A trim between the opening of two segments, of those after the first opened and not of the last: the journal
/// begins after the last one gone, and what was opened before is not taken for its head. It is read from there
/// through to what is published.
#[test]
fn what_was_opened_before_a_segment_found_gone_is_not_the_journal_s_head() {
    for opens in 1..4 {
        let machine = Machine::new();
        let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        for n in 0..6u8 {
            writer.transact(|db| db.put(b"t", &[n], &[n; 600 << 10]).map(|_| ())).expect("it is committed");
        }
        let listed = machine.process().segments().expect("listed");
        let last = writer.lock_file().committed();
        // Two checkpoints, the second of which trims to the first's: the segments of the six but the last.
        let left = Cell::new(opens);
        let mut stalling = Hooked::new(machine.process(), |call| {
            if call != Call::Opened || left.get() == 0 {
                return;
            }
            left.set(left.get() - 1);
            if left.get() == 0 {
                writer.checkpoint().expect("it is taken");
                writer.transact(|db| db.put(b"u", b"k", b"v").map(|_| ())).expect("it is committed");
                writer.checkpoint().expect("it is taken");
            }
        });
        let mut journal = Journal::open(&mut stalling, WHICH, LEAST).expect("it is found");
        assert_eq!(left.get(), 0, "it stalled");
        let kept = machine.process().segments().expect("listed");
        assert!(
            listed.len() >= 5 && kept[0] > listed[opens as usize] && listed.contains(&kept[0]),
            "{listed:?} {kept:?}"
        );
        let mut reading = journal.read();
        let mut read = Seq::NONE;
        while let Some((_, record)) = reading.next(&mut stalling).expect("it is read") {
            if let Kind::Commit { seq, .. } = record.kind {
                read = read.max(seq);
            }
        }
        assert!(read >= last, "after {opens} opened, read to {read:?} of {last:?}");
    }
}
