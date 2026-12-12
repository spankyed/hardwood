//! The journal over the simulated machine: what is appended is read back in order across seals, what was
//! synced is there after a crash and what is read is a prefix of what was appended, nothing past the tail is
//! read, and reading starts at the newest run of segments.
use std::cell::RefCell;

use hardwood_format::file::Database;
use hardwood_format::journal::{Kind, Op, Record, Segment, Writer};
use hardwood_format::seq::Seq;
use hardwood_sim::machine::{Machine, Name, Process};

use hardwood_format::Malformed;
use hardwood_kernel::journal::{Error, Journal, LEAST, Place, SEAL};
use hardwood_kernel::system::{Fault, File, How, Lock, System};

const WHICH: Database = [7; 16];
const OTHER: Database = [8; 16];

/// A value that fills about a fifth of a segment, so a few records move the journal on.
const FIFTH: usize = (LEAST / 5) as usize;

fn put(value: &[u8]) -> [Op<'_>; 1] {
    [Op::Put { tree: b"t", key: b"k", value }]
}

fn commit(n: u32) -> Kind {
    Kind::Commit { seq: Seq::new(1, n), content: [n as u8; 16] }
}

/// What reading the journal from where it is gives: each record's kind, place and first value's length.
fn read_all(journal: &mut Journal<<Process as System>::File>, process: &mut Process) -> Vec<(Place, Kind, usize)> {
    let mut reading = journal.read();
    let mut read = Vec::new();
    while let Some((place, record)) = reading.next(process).expect("the system answers") {
        let len = match record.ops().next() {
            Some(Op::Put { value, .. }) => value.len(),
            _ => 0,
        };
        read.push((place, record.kind, len));
    }
    let (tail, chain) = reading.end();
    journal.at(tail, chain);
    read
}

/// The commits among what was read, by their number.
fn commits(read: &[(Place, Kind, usize)]) -> Vec<u32> {
    read.iter()
        .filter_map(|(_, kind, _)| match kind {
            Kind::Commit { seq, .. } => Some(seq.place()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_new_journal_is_one_segment_made_and_synced_with_nothing_in_it() {
    let machine = Machine::new();
    let mut process = machine.process();
    let journal = Journal::make(&mut process, WHICH, LEAST).expect("it is made");
    assert_eq!((journal.tail(), journal.chain()), (Place::head(0), None));
    let synced = machine.synced(Name::Segment(0)).expect("it is there");
    assert_eq!(synced.len() as u64, LEAST);
    assert_eq!(Segment::from_bytes(&synced), Ok(Segment { database: WHICH, number: 0 }));
    machine.restart(1);
    let mut process = machine.process();
    let mut journal = Journal::open(&mut process, WHICH, LEAST).expect("it is there");
    assert!(read_all(&mut journal, &mut process).is_empty());
    assert_eq!((journal.tail(), journal.chain()), (Place::head(0), None));
}

#[test]
fn records_are_read_back_in_order_across_seals_and_the_tail_is_where_reading_ends() {
    let machine = Machine::new();
    let mut process = machine.process();
    let mut journal = Journal::make(&mut process, WHICH, LEAST).expect("it is made");
    let value = vec![3; FIFTH];
    let mut places = Vec::new();
    for n in 1..=12 {
        places.push(journal.append(&mut process, commit(n), 1, Seq::NONE, &put(&value)).expect("it is appended"));
    }
    let (tail, chain) = (journal.tail(), journal.chain());
    // Four records a segment, the fifth leaving no room for a seal.
    assert_eq!(places.iter().map(|place| place.segment).collect::<Vec<_>>(), [0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2]);
    assert_eq!(places[4], Place::head(1));
    let mut process = machine.process();
    let mut again = Journal::open(&mut process, WHICH, LEAST).expect("it is there");
    let read = read_all(&mut again, &mut process);
    assert_eq!(commits(&read), (1..=12).collect::<Vec<_>>());
    let seals: Vec<_> = read.iter().filter(|(_, kind, _)| matches!(kind, Kind::Seal { .. })).collect();
    assert_eq!(
        seals.iter().map(|(_, kind, _)| *kind).collect::<Vec<_>>(),
        [Kind::Seal { next: 1 }, Kind::Seal { next: 2 }]
    );
    let at: Vec<Place> =
        read.iter().filter(|(_, kind, _)| matches!(kind, Kind::Commit { .. })).map(|(place, ..)| *place).collect();
    assert_eq!(at, places);
    assert!(read.iter().all(|(_, kind, len)| *len == FIFTH || matches!(kind, Kind::Seal { .. })));
    assert_eq!((again.tail(), again.chain()), (tail, chain));
    // Appended after, by this process, it is read after.
    again.append(&mut process, commit(13), 1, Seq::NONE, &put(b"v")).expect("it is appended");
    let mut process = machine.process();
    let mut third = Journal::open(&mut process, WHICH, LEAST).expect("it is there");
    assert_eq!(commits(&read_all(&mut third, &mut process)), (1..=13).collect::<Vec<_>>());
}

#[test]
fn a_seal_is_appended_only_where_the_next_record_would_leave_no_room_for_one() {
    let machine = Machine::new();
    let mut process = machine.process();
    let mut journal = Journal::make(&mut process, WHICH, LEAST).expect("it is made");
    // The largest record there is fits in a segment of the least size, and leaves exactly a seal's room: a
    // header of 40, a commit's 24, and a put of one tree, one key and the value.
    assert_eq!((LEAST, SEAL), (Segment::BYTES as u64 + Record::MOST as u64 + 48, 48));
    let value = vec![1; Record::MOST - 40 - 24 - (1 + 5 + 5 + 4)];
    assert_eq!(journal.append(&mut process, commit(1), 1, Seq::NONE, &put(&value)), Ok(Place::head(0)));
    assert_eq!(journal.tail(), Place { segment: 0, at: Segment::BYTES as u64 + Record::MOST as u64 });
    // So anything after it goes on.
    assert_eq!(journal.append(&mut process, commit(2), 1, Seq::NONE, &[]), Ok(Place::head(1)));
    let mut process = machine.process();
    let mut again = Journal::open(&mut process, WHICH, LEAST).expect("it is there");
    let read = read_all(&mut again, &mut process);
    assert_eq!(read[1], (Place { segment: 0, at: LEAST - SEAL }, Kind::Seal { next: 1 }, 0));
    assert_eq!(commits(&read), [1, 2]);
}

#[test]
fn after_a_crash_what_was_synced_is_there_and_what_is_read_is_a_prefix_of_what_was_appended() {
    // Large records move the journal across seals; a record smaller than a sector can outlive a crash without
    // a sync, as a large one all but never does.
    let (large, small) = (vec![5; FIFTH / 3], vec![5; 8]);
    let (mut lost, mut kept) = (0, 0);
    for seed in 0..80 {
        let value = if seed % 2 == 0 { &large } else { &small };
        let machine = Machine::new();
        let mut process = machine.process();
        let mut journal = Journal::make(&mut process, WHICH, LEAST).expect("it is made");
        let synced_through = 1 + (seed % 17) as u32;
        for n in 1..=20 {
            journal.append(&mut process, commit(n), 1, Seq::NONE, &put(value)).expect("it is appended");
            if n == synced_through {
                journal.sync().expect("it syncs");
            }
        }
        machine.restart(seed);
        let mut process = machine.process();
        let mut again = Journal::open(&mut process, WHICH, LEAST).expect("it is there");
        let read = commits(&read_all(&mut again, &mut process));
        assert!(read.len() >= synced_through as usize, "seed {seed}: {read:?}");
        assert_eq!(read, (1..=read.len() as u32).collect::<Vec<_>>(), "seed {seed}");
        if read.len() < 20 {
            lost += 1;
        }
        if read.len() > synced_through as usize {
            kept += 1;
        }
        // Appending goes on from there, and reading after reads it after what survived.
        again.append(&mut process, commit(99), 1, Seq::NONE, &put(b"v")).expect("it is appended");
        let mut process = machine.process();
        let mut third = Journal::open(&mut process, WHICH, LEAST).expect("it is there");
        let mut expected = read.clone();
        expected.push(99);
        assert_eq!(commits(&read_all(&mut third, &mut process)), expected, "seed {seed}");
    }
    // A crash loses what was not synced, and keeps some of it too.
    assert!(lost > 0 && kept > 0, "{lost} lost something, and {kept} kept something not synced");
}

#[test]
fn what_is_past_the_tail_is_dead_and_written_over() {
    let machine = Machine::new();
    let mut process = machine.process();
    let mut journal = Journal::make(&mut process, WHICH, LEAST).expect("it is made");
    journal.append(&mut process, commit(1), 1, Seq::NONE, &put(b"one")).expect("it is appended");
    let (tail, chain) = (journal.tail(), journal.chain());
    // A transaction of three records whose writer died before its commit: what a part follows is whole.
    for _ in 0..3 {
        journal.append(&mut process, Kind::Part, 1, Seq::NONE, &put(&[9; 64])).expect("it is appended");
    }
    // A writer that finds them reads them from the tail, and finds no commit.
    journal.at(tail, chain);
    let read = read_all(&mut journal, &mut process);
    assert_eq!(read.iter().map(|(_, kind, _)| *kind).collect::<Vec<_>>(), [Kind::Part; 3]);
    // So it goes back, and writes over them with something shorter.
    journal.at(tail, chain);
    journal.append(&mut process, commit(2), 1, Seq::NONE, &put(b"two")).expect("it is appended");
    let mut process = machine.process();
    let mut again = Journal::open(&mut process, WHICH, LEAST).expect("it is there");
    let read = read_all(&mut again, &mut process);
    assert_eq!(commits(&read), [1, 2]);
    assert_eq!(read.len(), 2, "the parts after the shorter commit are whole and follow nothing read");
}

#[test]
fn a_whole_commit_a_dead_writer_left_past_the_tail_is_read_from_the_tail_and_a_torn_one_is_not() {
    let machine = Machine::new();
    let mut process = machine.process();
    let mut journal = Journal::make(&mut process, WHICH, LEAST).expect("it is made");
    journal.append(&mut process, commit(1), 1, Seq::NONE, &put(b"one")).expect("it is appended");
    // The tail as it was published, and a writer that appended a part and its commit and died before publishing.
    let (tail, chain) = (journal.tail(), journal.chain());
    journal.append(&mut process, Kind::Part, 1, Seq::NONE, &put(b"part")).expect("it is appended");
    let end = journal.append(&mut process, commit(2), 1, Seq::NONE, &put(b"two")).expect("it is appended");
    let after = (journal.tail(), journal.chain());
    let mut process = machine.process();
    let mut next = Journal::open(&mut process, WHICH, LEAST).expect("it is there");
    next.at(tail, chain);
    let read = read_all(&mut next, &mut process);
    assert_eq!(read.iter().map(|(_, kind, _)| *kind).collect::<Vec<_>>(), [Kind::Part, commit(2)]);
    assert_eq!((next.tail(), next.chain()), after);
    // The same commit with its last byte not written is not whole: the reading ends before it.
    let mut segment = process.segment(0, false).expect("the system answers").expect("it is there");
    let last = after.0.at - 1;
    let mut byte = [0];
    segment.copy_out(last, &mut byte).expect("it is read");
    segment.write(last, &[byte[0] ^ 1]).expect("it is written");
    next.at(tail, chain);
    let read = read_all(&mut next, &mut process);
    assert_eq!(read.iter().map(|(_, kind, _)| *kind).collect::<Vec<_>>(), [Kind::Part]);
    assert_eq!(next.tail(), end);
}

#[test]
fn a_transaction_gone_over_across_a_seal_leaves_nothing_read_in_the_segment_after() {
    let machine = Machine::new();
    let mut process = machine.process();
    let mut journal = Journal::make(&mut process, WHICH, LEAST).expect("it is made");
    let value = vec![2; FIFTH];
    for n in 1..=3 {
        journal.append(&mut process, commit(n), 1, Seq::NONE, &put(&value)).expect("it is appended");
    }
    let (tail, chain) = (journal.tail(), journal.chain());
    // Parts that seal the segment and go on into the next, then a death before the commit.
    for _ in 0..3 {
        journal.append(&mut process, Kind::Part, 1, Seq::NONE, &put(&value)).expect("it is appended");
    }
    assert_eq!(journal.tail().segment, 1);
    journal.at(tail, chain);
    journal.append(&mut process, commit(4), 1, Seq::NONE, &put(b"four")).expect("it is appended");
    let mut process = machine.process();
    let mut again = Journal::open(&mut process, WHICH, LEAST).expect("it is there");
    let read = read_all(&mut again, &mut process);
    assert_eq!(commits(&read), [1, 2, 3, 4]);
    assert_eq!(read.len(), 4);
    assert_eq!(again.tail().segment, 0);
    // The next to leave the segment seals it again and writes over the dead head of the one after.
    for n in 5..=7 {
        again.append(&mut process, commit(n), 1, Seq::NONE, &put(&value)).expect("it is appended");
    }
    let mut process = machine.process();
    let mut third = Journal::open(&mut process, WHICH, LEAST).expect("it is there");
    assert_eq!(commits(&read_all(&mut third, &mut process)), (1..=7).collect::<Vec<_>>());
}

/// A process keeps the length it made a segment, and asks again only where a record would not fit by it (W10):
/// another process, whose segments are longer, may have made the segment again longer since, after a seal that this
/// process's write of it failed. So what the first process does not know of reaches it by asking, and it fills the
/// longer segment where a process that asked at every append would, not sealing it where it once ended.
#[test]
fn a_segment_another_made_longer_is_written_to_its_end_and_not_sealed_where_it_was_known_to_end() {
    let machine = Machine::new();
    let mut process = machine.process();
    let mut journal = Journal::make(&mut process, WHICH, LEAST).expect("it is made");
    // Made again longer, as a maker of segments twice as long makes it.
    let mut other = machine.process();
    let mut made = other.segment(0, false).expect("the system answers").expect("it is there");
    made.grow(2 * LEAST).expect("it grows");
    let value = vec![5; FIFTH];
    for n in 1..=7 {
        journal.append(&mut process, commit(n), 1, Seq::NONE, &put(&value)).expect("it is appended");
    }
    let tail = journal.tail();
    assert_eq!(tail.segment, 0, "sealed where the segment was known to end");
    assert!(tail.at > LEAST, "{tail:?} is not past where the segment was known to end");
    let mut process = machine.process();
    let mut again = Journal::open(&mut process, WHICH, LEAST).expect("it is there");
    let read = read_all(&mut again, &mut process);
    assert!(read.iter().all(|(place, kind, _)| place.segment == 0 && !matches!(kind, Kind::Seal { .. })), "{read:?}");
    assert_eq!(commits(&read), (1..=7).collect::<Vec<_>>());
}

/// A segment whose making a process with longer segments cut short is made again no shorter by one whose segments
/// are shorter (W22): the door makes them at 16 MiB, and a process given less, as a check's is, may be the next to
/// seal into it. It is made again as long as it was, and filled to its end.
#[test]
fn a_segment_whose_making_a_longer_maker_cut_short_is_made_again_no_shorter() {
    let machine = Machine::new();
    let mut process = machine.process();
    let mut journal = Journal::make(&mut process, WHICH, LEAST).expect("it is made");
    journal.append(&mut process, commit(1), 1, Seq::NONE, &put(b"one")).expect("it is appended");
    // The next segment made twice as long by another, and nothing more: its header never written.
    let mut other = machine.process();
    let mut made = other.segment(1, true).expect("the system answers").expect("it is made");
    made.grow(2 * LEAST).expect("it grows");
    let value = vec![4; FIFTH];
    for n in 2..=12 {
        journal.append(&mut process, commit(n), 1, Seq::NONE, &put(&value)).expect("it is appended");
    }
    let tail = journal.tail();
    assert_eq!(tail.segment, 1, "sealed into the segment the other began");
    assert!(tail.at > LEAST, "{tail:?} is not past where a segment of its own would end");
    let mut process = machine.process();
    let file = process.segment(1, false).expect("the system answers").expect("it is there");
    assert_eq!(file.len(), 2 * LEAST, "made again as long as it was");
    let mut again = Journal::open(&mut process, WHICH, LEAST).expect("it is there");
    assert_eq!(commits(&read_all(&mut again, &mut process)), (1..=12).collect::<Vec<_>>());
}

#[test]
fn a_segment_whose_making_was_cut_short_is_not_read_and_is_made_again() {
    let machine = Machine::new();
    let mut process = machine.process();
    let mut journal = Journal::make(&mut process, WHICH, LEAST).expect("it is made");
    journal.append(&mut process, commit(1), 1, Seq::NONE, &put(b"one")).expect("it is appended");
    // The next segment made, and nothing more: its header never written.
    let made = process.segment(1, true).expect("the system answers").expect("it is made");
    assert_eq!(made.len(), 0);
    let mut process = machine.process();
    let mut again = Journal::open(&mut process, WHICH, LEAST).expect("it is there");
    assert_eq!(commits(&read_all(&mut again, &mut process)), [1]);
    let value = vec![4; FIFTH];
    for n in 2..=6 {
        again.append(&mut process, commit(n), 1, Seq::NONE, &put(&value)).expect("it is appended");
    }
    assert_eq!(again.tail().segment, 1);
    assert_eq!(
        Segment::from_bytes(&machine.synced(Name::Segment(1)).expect("it is there")),
        Ok(Segment { database: WHICH, number: 1 })
    );
    let mut process = machine.process();
    let mut third = Journal::open(&mut process, WHICH, LEAST).expect("it is there");
    assert_eq!(commits(&read_all(&mut third, &mut process)), (1..=6).collect::<Vec<_>>());
}

#[test]
fn reading_starts_at_the_newest_run_and_a_segment_back_across_a_gap_is_no_part_of_it() {
    let machine = Machine::new();
    let mut process = machine.process();
    let mut journal = Journal::make(&mut process, WHICH, LEAST).expect("it is made");
    let value = vec![6; FIFTH];
    for n in 1..=12 {
        journal.append(&mut process, commit(n), 1, Seq::NONE, &put(&value)).expect("it is appended");
    }
    // Segment 1 deleted and segment 0 not, as a loss of power can leave a trim.
    process.delete_segment(1).expect("the system answers");
    let mut process = machine.process();
    let mut again = Journal::open(&mut process, WHICH, LEAST).expect("it is there");
    assert_eq!(again.tail(), Place::head(2));
    // The first record of the run is taken on its own checksum.
    assert_eq!(commits(&read_all(&mut again, &mut process)), [9, 10, 11, 12]);
}

#[test]
fn trimming_deletes_every_segment_before_and_reading_begins_after_them() {
    let machine = Machine::new();
    let mut process = machine.process();
    let mut journal = Journal::make(&mut process, WHICH, LEAST).expect("it is made");
    let value = vec![6; FIFTH];
    for n in 1..=10 {
        journal.append(&mut process, commit(n), 1, Seq::NONE, &put(&value)).expect("it is appended");
    }
    journal.trim(&mut process, 2).expect("it trims");
    assert_eq!(process.segments(), Ok(vec![2]));
    journal.append(&mut process, commit(11), 1, Seq::NONE, &put(&value)).expect("it is appended");
    let mut process = machine.process();
    let mut again = Journal::open(&mut process, WHICH, LEAST).expect("it is there");
    assert_eq!(commits(&read_all(&mut again, &mut process)), [9, 10, 11]);
}

#[test]
fn a_journal_whose_segments_are_not_its_own_or_not_whole_is_refused() {
    let machine = Machine::new();
    let mut process = machine.process();
    assert_eq!(Journal::open(&mut process, WHICH, LEAST).map(|_| ()), Err(Error::NoJournal));
    let mut journal = Journal::make(&mut process, WHICH, LEAST).expect("it is made");
    assert_eq!(
        Journal::open(&mut process, OTHER, LEAST).map(|_| ()),
        Err(Error::OtherDatabase { number: 0, database: WHICH })
    );
    let value = vec![6; FIFTH];
    for n in 1..=10 {
        journal.append(&mut process, commit(n), 1, Seq::NONE, &put(&value)).expect("it is appended");
    }
    // A segment of the run that is not the highest, its header damaged.
    let mut middle = process.segment(1, false).expect("the system answers").expect("it is there");
    middle.write(3, &[0]).expect("it is written");
    assert!(matches!(Journal::open(&mut process, WHICH, LEAST), Err(Error::Segment { number: 1, .. })));
    // Its header saying another number.
    middle.write(0, &Segment { database: WHICH, number: 5 }.to_bytes()).expect("it is written");
    assert_eq!(Journal::open(&mut process, WHICH, LEAST).map(|_| ()), Err(Error::Misnumbered { number: 1, says: 5 }));
    // The highest, its header damaged with records in it, or whole and of another version with none: it was made, and is
    // not passed over as one whose making was cut short.
    middle.write(0, &Segment { database: WHICH, number: 1 }.to_bytes()).expect("it is written");
    let highest = journal.tail().segment;
    let mut last = process.segment(highest, false).expect("the system answers").expect("it is there");
    let whole = Segment { database: WHICH, number: highest }.to_bytes();
    for at in 0..whole.len() {
        let mut damaged = whole;
        damaged[at] ^= 0x10;
        last.write(0, &damaged).expect("it is written");
        let opened = Journal::open(&mut process, WHICH, LEAST).map(|_| ());
        assert!(matches!(opened, Err(Error::Segment { number, .. }) if number == highest), "byte {at}: {opened:?}");
    }
    last.write(0, &[0; Segment::BYTES]).expect("it is written");
    assert!(matches!(Journal::open(&mut process, WHICH, LEAST), Err(Error::Segment { .. })));
    last.write(0, &whole).expect("it is written");
    assert!(Journal::open(&mut process, WHICH, LEAST).is_ok());
    let next = highest + 1;
    let mut made = process.segment(next, true).expect("the system answers").expect("it is made");
    made.grow(LEAST).expect("it grows");
    let mut other = Segment { database: WHICH, number: next }.to_bytes();
    for (at, to) in [(8, 9), (12, 1)] {
        let was = other[at];
        other[at] = to;
        let checksum = hardwood_format::hash::crc32c(0, &other[..40]).to_le_bytes();
        other[40..].copy_from_slice(&checksum);
        made.write(0, &other).expect("it is written");
        let opened = Journal::open(&mut process, WHICH, LEAST).map(|_| ());
        assert!(matches!(opened, Err(Error::Segment { number, .. }) if number == next), "byte {at}: {opened:?}");
        other[at] = was;
    }
    // Its header torn and nothing in it, it was cut short.
    made.write(0, &[0x5A; 20]).expect("it is written");
    made.write(20, &[0; 24]).expect("it is written");
    assert!(Journal::open(&mut process, WHICH, LEAST).is_ok());
    // One that is not the highest was used, though its header and its first record read as zeros.
    middle.write(0, &[0; Segment::BYTES + 64]).expect("it is written");
    assert!(matches!(Journal::open(&mut process, WHICH, LEAST), Err(Error::Segment { number: 1, .. })));
    // A segment whose header is only cut short is not read when it is the only one, nor any record in it.
    let machine = Machine::new();
    let mut process = machine.process();
    process.segment(0, true).expect("the system answers").expect("it is made");
    assert_eq!(Journal::open(&mut process, WHICH, LEAST).map(|_| ()), Err(Error::NoJournal));
}

#[test]
fn a_seal_that_names_a_segment_other_than_the_next_is_refused_as_damage() {
    let machine = Machine::new();
    let mut process = machine.process();
    let mut journal = Journal::make(&mut process, WHICH, LEAST).expect("it is made");
    journal.append(&mut process, commit(1), 1, Seq::NONE, &put(b"one")).expect("it is appended");
    // Whole, and following the record before it: only a writer that is wrong writes it.
    let mut seal = [0; 64];
    let follows = journal.chain().expect("a record was appended");
    let len = Writer::new(&mut seal, Kind::Seal { next: 5 }, 1, Seq::NONE, follows).expect("there is room").finish();
    let mut segment = process.segment(0, false).expect("the system answers").expect("it is there");
    segment.write(journal.tail().at, &seal[..len]).expect("it is written");
    let mut process = machine.process();
    let mut again = Journal::open(&mut process, WHICH, LEAST).expect("it is there");
    let mut reading = again.read();
    assert!(reading.next(&mut process).expect("the system answers").is_some());
    assert_eq!(reading.next(&mut process).map(|read| read.is_some()), Err(Error::Seal { number: 0, next: 5 }));
    assert_eq!(reading.next(&mut process).map(|read| read.is_some()), Ok(false));
}

#[test]
fn a_seal_or_a_record_too_large_is_refused_and_nothing_is_written() {
    let machine = Machine::new();
    let mut process = machine.process();
    let mut journal = Journal::make(&mut process, WHICH, LEAST).expect("it is made");
    let seal = journal.append(&mut process, Kind::Seal { next: 1 }, 1, Seq::NONE, &[]);
    assert_eq!(seal, Err(Error::NotASeal));
    let epoch =
        journal.append(&mut process, Kind::Epoch { stands_on: Seq::NONE, before: Seq::NONE }, 1, Seq::NONE, &put(b"v"));
    assert_eq!(epoch, Err(Error::NotASeal));
    let large = vec![0; Record::MOST];
    assert_eq!(journal.append(&mut process, commit(1), 1, Seq::NONE, &put(&large)), Err(Error::TooLarge));
    assert_eq!((journal.tail(), journal.chain()), (Place::head(0), None));
    let mut process = machine.process();
    let mut again = Journal::open(&mut process, WHICH, LEAST).expect("it is there");
    assert!(read_all(&mut again, &mut process).is_empty());
}

#[test]
fn what_the_journal_says_of_itself() {
    let machine = Machine::new();
    let mut process = machine.process();
    let journal = Journal::make(&mut process, WHICH, LEAST).expect("it is made");
    let said = format!("{journal:?}");
    assert!(said.contains("tail: Place { segment: 0, at: 44 }") && said.contains("segments: [0]"), "{said}");
    let mut journal = journal;
    let reading = journal.read();
    let said = format!("{reading:?}");
    assert!(said.contains("at: Place { segment: 0, at: 44 }") && said.contains("done: false"), "{said}");
    let errors = [
        (Error::NoJournal, "there is no journal segment whose header is whole"),
        (Error::Misnumbered { number: 1, says: 5 }, "journal segment 1 says it is 5"),
        (Error::OtherDatabase { number: 2, database: OTHER }, "journal segment 2 is of another database"),
        (Error::Seal { number: 3, next: 7 }, "a seal in journal segment 3 names segment 7"),
        (Error::Missing(4), "journal segment 4 is not there"),
        (Error::TooLarge, "a record is larger than a record may be"),
        (Error::NotASeal, "the journal appends its own seals"),
        (Error::System(Fault::Full), "the system has no room"),
        (Error::Segment { number: 6, why: Malformed::NotAJournal }, "journal segment 6: not a segment of a journal"),
    ];
    for (error, says) in errors {
        assert_eq!(error.to_string(), says);
    }
    assert_eq!(Error::from(Fault::Full), Error::System(Fault::Full));
}

#[test]
#[should_panic(expected = "no room for the largest record")]
fn a_segment_too_small_for_the_largest_record_is_refused() {
    let machine = Machine::new();
    let mut process = machine.process();
    let _ = Journal::make(&mut process, WHICH, LEAST - 1);
}

#[test]
fn a_seal_is_the_bytes_it_is_said_to_be() {
    let mut bytes = [0; 64];
    let len = hardwood_format::journal::Writer::new(&mut bytes, Kind::Seal { next: 1 }, 1, Seq::NONE, [0; 16])
        .expect("there is room")
        .finish();
    assert_eq!(len as u64, SEAL);
}

/// What a segment holds, read whole.
fn bytes_of(process: &mut Process, segment: u64) -> Vec<u8> {
    let file = process.segment(segment, false).expect("the system answers").expect("it is there");
    let mut bytes = vec![0; file.len() as usize];
    file.copy_out(0, &mut bytes).expect("it is read");
    bytes
}

/// What is given up across a seal is zeros, from where it began to the end of its segment and in the next past its
/// header, and every segment is as long as it was, what came before untouched.
#[test]
fn what_is_given_up_across_a_seal_is_zeros_and_no_segment_grows() {
    let machine = Machine::new();
    let mut process = machine.process();
    let mut journal = Journal::make(&mut process, WHICH, LEAST).expect("it is made");
    journal.append(&mut process, commit(1), 1, Seq::NONE, &put(b"kept")).expect("it is appended");
    let (from, chain) = (journal.tail(), journal.chain());
    let before = bytes_of(&mut process, 0);
    let value = vec![9; FIFTH];
    // A segment holds no more than five records of a fifth of it: by the sixth, the journal went on.
    let mut appended = 0;
    while journal.tail().segment == 0 {
        assert!(appended < 6, "{appended} records of a fifth of a segment and the journal is still in its first");
        journal.append(&mut process, Kind::Part, 1, Seq::NONE, &put(&value)).expect("it is appended");
        appended += 1;
    }
    journal.give_up(&mut process, from, chain).expect("it is given up");
    assert_eq!((journal.tail(), journal.chain()), (from, chain));
    let (first, next) = (bytes_of(&mut process, 0), bytes_of(&mut process, 1));
    assert_eq!((first.len() as u64, next.len() as u64), (LEAST, LEAST));
    assert_eq!(first[..from.at as usize], before[..from.at as usize]);
    assert!(first[from.at as usize..].iter().all(|byte| *byte == 0), "past where it began");
    let head = Place::head(1).at as usize;
    assert!(next[head..].iter().all(|byte| *byte == 0), "past the next segment's header");
}

/// What a write cut short left past where reading stopped is found wherever it lies within a record's most of it:
/// past the first piece looked at, and in the last of a segment, shorter than the rest; and zeros there are not.
#[test]
fn what_lies_past_where_reading_stopped_is_found_to_the_segment_s_end() {
    let machine = Machine::new();
    let mut process = machine.process();
    let mut journal = Journal::make(&mut process, WHICH, LEAST).expect("it is made");
    journal.append(&mut process, commit(1), 1, Seq::NONE, &put(b"read")).expect("it is appended");
    let stopped = journal.tail();
    assert_eq!(journal.cut_past(&mut process, stopped), Ok(false));
    let mut file = process.segment(0, false).expect("the system answers").expect("it is there");
    let len = file.len();
    let near_the_end = Place { segment: 0, at: len - 70_000 };
    for (from, byte) in [(stopped, stopped.at + (1 << 16) + 7), (near_the_end, len - 1)] {
        file.write(byte, &[1]).expect("it is written");
        assert_eq!(journal.cut_past(&mut process, from), Ok(true), "a byte at {byte}");
        file.write(byte, &[0]).expect("it is written");
        assert_eq!(journal.cut_past(&mut process, from), Ok(false), "none at {byte}");
    }
}

/// A process whose segment files let another process act once, right after the first read of segment 1's header:
/// what a process scheduled between two of this one's calls does.
struct Racing<'a> {
    process: Process,
    after_header: &'a dyn Fn(),
}

struct RacingFile<'a> {
    file: <Process as System>::File,
    number: Option<u64>,
    after_header: &'a dyn Fn(),
}

impl File for RacingFile<'_> {
    fn len(&self) -> u64 {
        self.file.len()
    }

    fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
        let read = self.file.copy_out(at, into);
        if self.number == Some(1) && at == 0 && into.len() == Segment::BYTES {
            (self.after_header)();
        }
        read
    }

    fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
        self.file.write(at, bytes)
    }

    fn grow(&mut self, len: u64) -> Result<(), Fault> {
        self.file.grow(len)
    }

    fn sync(&mut self) -> Result<(), Fault> {
        self.file.sync()
    }
}

impl<'a> System for Racing<'a> {
    type File = RacingFile<'a>;
    type Shared = <Process as System>::Shared;

    fn data(&mut self) -> Result<Self::File, Fault> {
        Ok(RacingFile { file: self.process.data()?, number: None, after_header: self.after_header })
    }

    fn segments(&self) -> Result<Vec<u64>, Fault> {
        self.process.segments()
    }

    fn segment(&mut self, number: u64, make: bool) -> Result<Option<Self::File>, Fault> {
        let after_header = self.after_header;
        Ok(self.process.segment(number, make)?.map(|file| RacingFile { file, number: Some(number), after_header }))
    }

    fn delete_segment(&mut self, number: u64) -> Result<(), Fault> {
        self.process.delete_segment(number)
    }

    fn sync_directory(&mut self) -> Result<(), Fault> {
        self.process.sync_directory()
    }

    fn shared(&mut self, words: usize) -> Result<Self::Shared, Fault> {
        self.process.shared(words)
    }

    fn slots(&mut self, of: u64, block: u32, words: usize) -> Result<Option<Self::Shared>, Fault> {
        self.process.slots(of, block, words)
    }

    fn me(&self) -> u64 {
        self.process.me()
    }

    fn others(&self) -> Result<Vec<u64>, Fault> {
        self.process.others()
    }

    fn forget(&mut self, other: u64) -> Result<(), Fault> {
        self.process.forget(other)
    }

    fn lock(&mut self, which: Lock, how: How, wait: bool) -> Result<bool, Fault> {
        self.process.lock(which, how, wait)
    }

    fn unlock(&mut self, which: Lock) -> Result<(), Fault> {
        self.process.unlock(which)
    }

    fn wait(&self, word: usize, while_it_holds: u64, at_most: u64) -> Result<(), Fault> {
        self.process.wait(word, while_it_holds, at_most)
    }

    fn wake(&self, word: usize) -> Result<(), Fault> {
        self.process.wake(word)
    }

    fn now(&self) -> u64 {
        self.process.now()
    }
}

/// Another process makes the next segment while this one opens the journal: its header and then its first record,
/// between the open's read of the header, which finds none, and its look for a record past it. The open reads the
/// segment as made, not as damaged: a making writes the header before any record, so a record seen means the header
/// was there first. Found by a schedule of `checkpoint.rs` (a process that joins while another trims the journal).
#[test]
fn a_segment_made_between_an_opens_two_reads_of_it_is_read_as_made() {
    let machine = Machine::new();
    let mut process = machine.process();
    let mut journal = Journal::make(&mut process, WHICH, LEAST).expect("it is made");
    journal.append(&mut process, commit(1), 1, Seq::NONE, &put(b"one")).expect("it is appended");
    // The next segment begun by another process: made and grown, its header not yet written.
    let mut maker = machine.process();
    let mut made = maker.segment(1, true).expect("the system answers").expect("it is made");
    made.grow(LEAST).expect("it grows");
    let made = RefCell::new(Some(made));
    let finish = || {
        if let Some(mut made) = made.borrow_mut().take() {
            made.write(0, &Segment { database: WHICH, number: 1 }.to_bytes()).expect("it is written");
            made.write(Place::head(1).at, &[7; 4]).expect("it is written");
        }
    };
    let mut racing = Racing { process: machine.process(), after_header: &finish };
    let opened = Journal::open(&mut racing, WHICH, LEAST);
    assert!(made.borrow().is_none(), "the other process made the segment between the open's reads");
    assert!(opened.is_ok(), "{:?}", opened.err());
}
