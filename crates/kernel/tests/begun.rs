//! A write begun from a read (`Hold::begin_from`), what a unit held across calls becomes at its first write: it takes
//! the writer, and is refused if a commit since the read's snapshot changed what was read, by the journal while it
//! holds every commit since and by the stamps once it does not.

use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Error, Hold, Reader};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::tree::{self, At};
use hardwood_sim::machine::{Machine, Name, Process};

const WHICH: [u8; 16] = *b"a database's own";

/// A database with the key `a` in the tree `t`, a process that reads it, and another that writes.
fn made() -> (Machine, Hold<Process>, Hold<Process>) {
    let machine = Machine::new();
    let mut writer = Hold::make(machine.process(), 4096, WHICH, LEAST, 1).expect("it is made");
    writer.transact(|db| db.put(b"t", b"a", b"1").map(|_| ())).expect("it is committed");
    let reading = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
    (machine, reading, writer)
}

/// A read of the key `a`, tracked.
fn read_a(hold: &mut Hold<Process>) -> Reader<Process> {
    let mut reader = hold.read().expect("it reads");
    reader
        .read(|tree| {
            tree.track();
            tree.get(At::Newest, b"t", b"a").map(|_| ())
        })
        .expect("it is read");
    reader
}

fn put(hold: &mut Hold<Process>, tree: &[u8], key: &[u8]) -> Seq {
    hold.transact(|db| db.put(tree, key, b"2").map(|_| ())).expect("it is committed").0
}

/// Commits of large values to another tree, each checkpointed, until the journal no longer holds every commit after
/// `since`: a trim deletes whole segments.
fn trimmed_past(hold: &mut Hold<Process>, since: Seq) {
    for n in 0..16u8 {
        if hold.changes(since).expect("it is read").is_none() {
            return;
        }
        hold.transact(|db| db.put(b"u", &[n], &vec![n; 600 << 10]).map(|_| ())).expect("it is committed");
        hold.checkpoint().expect("it is taken");
    }
    panic!("the journal still holds every commit after {since:?}");
}

/// The writer is free and no write is open: another begins and gives up.
fn let_go(hold: &mut Hold<Process>) {
    hold.begin().expect("the writer is free");
    hold.give_up().expect("it is given up");
}

#[test]
fn a_write_begun_from_a_read_nothing_since_changed_holds_the_writer_and_the_marks_set_before() {
    let (_machine, mut reading, mut writer) = made();
    let reader = read_a(&mut reading);
    let other = put(&mut writer, b"t", b"b");
    let begun = reading.begin_from(reader, 2).expect("nothing it read changed");
    assert!(begun > other, "it commits after what it was checked against");
    reading.tree().put(b"t", b"c", b"3").expect("it is put");
    reading.tree().rollback(2).expect("the second mark is set");
    reading.tree().rollback(1).expect("the first mark is set");
    assert_eq!(reading.tree().rollback(3), Err(tree::Error::NoSuchMark), "two marks, and no more");
    assert_eq!(reading.tree().get(At::Newest, b"t", b"c"), Ok(None), "the marks were set before it was put");
    reading.tree().put(b"t", b"d", b"3").expect("it is put");
    assert_eq!(reading.commit(), Ok(begun));
}

#[test]
fn a_write_begun_from_a_read_a_commit_since_changed_is_refused_by_the_journal_and_given_up() {
    let (_machine, mut reading, mut writer) = made();
    let reader = read_a(&mut reading);
    let since = reader.seq();
    put(&mut writer, b"t", b"a");
    assert!(reading.changes(since).expect("it is read").is_some(), "the journal holds every commit since");
    assert_eq!(reading.begin_from(reader, 1), Err(Error::Changed));
    let_go(&mut reading);
    let_go(&mut writer);
}

#[test]
fn a_write_begun_from_a_read_is_answered_by_the_stamps_once_the_journal_no_longer_holds_the_commits_since() {
    for changes_it in [false, true] {
        let (_machine, mut reading, mut writer) = made();
        let reader = read_a(&mut reading);
        let since = reader.seq();
        if changes_it {
            put(&mut writer, b"t", b"a");
        }
        trimmed_past(&mut writer, since);
        let begun = reading.begin_from(reader, 0);
        if changes_it {
            assert_eq!(begun, Err(Error::Changed));
            let_go(&mut reading);
        } else {
            begun.expect("no stamp says what it read changed");
            assert_eq!(reading.commit().map(|seq| seq > since), Ok(true));
        }
    }
}

#[test]
fn a_write_begun_from_a_read_of_a_tree_dropped_since_is_refused() {
    let (_machine, mut reading, mut writer) = made();
    let reader = read_a(&mut reading);
    let since = reader.seq();
    writer.transact(|db| db.drop_tree(b"t").map(|_| ())).expect("it is committed");
    trimmed_past(&mut writer, since);
    assert_eq!(reading.begin_from(reader, 0), Err(Error::Changed), "a tree not there has changed");
}

#[test]
fn a_write_begun_from_a_read_in_a_session_to_be_recovered_is_answered_expired() {
    let (machine, mut reading, mut writer) = made();
    let reader = read_a(&mut reading);
    machine.refuse_next_sync(Name::Segment(0));
    assert_eq!(writer.sync(), Err(Error::Poisoned), "a failed sync poisons the session");
    assert_eq!(reading.begin_from(reader, 0), Err(Error::Expired), "a recovery to come expires every snapshot");
}
