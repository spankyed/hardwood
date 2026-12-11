//! A hold's readers share one store, opened by the first read of an attachment: a second snapshot opens no data
//! file, and one after the process attaches again opens a store of its own. The store's end follows the file, so a
//! reader of a commit that grew the file reads it. A page that is damaged refuses the reads that reach it and no
//! others. And what the store believes of a page is what it summed there: a page written wrong where a number was
//! used again is summed, and refused, however the number was believed before.

use crate::hooked;

use std::cell::Cell;

use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Error, Hold};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::store;
use hardwood_kernel::system::{File, System};
use hardwood_kernel::tree::{self, At};
use hardwood_sim::machine::Machine;

use hooked::{Call, Hooked};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;

/// The value a commit `n` gives each of its rows, which marks the pages it wrote.
fn value(n: u8) -> Vec<u8> {
    vec![0xA0 ^ n; 300]
}

/// Commit `n`: every row of the tree `name` written again, so that the pages of the commit before are no longer
/// used and are free once nothing holds them.
fn rewrite<S: System>(hold: &mut Hold<S>, name: &[u8], n: u8) -> Seq {
    let (seq, ()) = hold
        .transact(|db| {
            for key in 0..6u8 {
                db.put(name, &[key], &value(n))?;
            }
            Ok(())
        })
        .expect("it is committed");
    seq
}

/// The pages of the data file that hold the rows commit `n` wrote.
fn pages_of(machine: &Machine, n: u8) -> Vec<u64> {
    let file = machine.process().data().expect("it is there");
    let mut bytes = vec![0; file.len() as usize];
    file.copy_out(0, &mut bytes).expect("it is read");
    let marked = value(n);
    let pages = bytes.chunks(PAGE as usize).enumerate();
    pages.filter(|(_, page)| page.windows(marked.len()).any(|w| w == marked)).map(|(at, _)| at as u64).collect()
}

/// Write one byte wrong in the body of a page, its header left as it was: what a write that went wrong leaves.
fn write_wrong(machine: &Machine, page: u64) {
    let mut file = machine.process().data().expect("it is there");
    let at = page * u64::from(PAGE) + u64::from(PAGE) / 2;
    let mut byte = [0];
    file.copy_out(at, &mut byte).expect("it is read");
    file.write(at, &[byte[0] ^ 0xFF]).expect("it is written");
}

fn damaged(answer: &Result<Option<Vec<u8>>, Error>) -> bool {
    matches!(answer, Err(Error::Tree(tree::Error::Store(store::Error::Damaged { .. }))))
}

fn get<S: System>(reader: &mut hardwood_kernel::commit::Reader<S>, name: &[u8]) -> Result<Option<Vec<u8>>, Error> {
    reader.read(|db| db.get(At::Newest, name, &[0]).map(|value| value.map(|bytes| bytes.to_vec())))
}

#[test]
fn a_second_snapshot_opens_no_data_file_and_one_after_the_process_attaches_again_opens_one() {
    let machine = Machine::new();
    let opened = Cell::new(0);
    let hooked = Hooked::new(machine.process(), |call| opened.set(opened.get() + usize::from(call == Call::Data)));
    let mut hold = Hold::make(hooked, PAGE, WHICH, LEAST, 1).expect("it is made");
    rewrite(&mut hold, b"a", 1);
    let made = opened.get();
    let mut first = hold.read().expect("it starts");
    assert_eq!(opened.get(), made + 1, "the first read opens the store its hold's readers share");
    let mut second = hold.read().expect("it starts");
    rewrite(&mut hold, b"a", 2);
    let mut third = hold.read().expect("it starts");
    assert_eq!(opened.get(), made + 1, "a second snapshot, and a third, open no data file");
    assert_eq!(get(&mut first, b"a"), Ok(Some(value(1))));
    assert_eq!(get(&mut second, b"a"), Ok(Some(value(1))));
    assert_eq!(get(&mut third, b"a"), Ok(Some(value(2))));
    // Recovered, the process attaches again: a reader of the attachment before is expired, and the next read opens a
    // store of its own.
    hold.lock_file().poison();
    hold.recover().expect("it recovers");
    assert_eq!(get(&mut third, b"a"), Err(Error::Expired));
    let opens = opened.get();
    let mut after = hold.read().expect("it starts");
    assert_eq!(opened.get(), opens + 1, "the first read after attaching again opens a store");
    assert_eq!(get(&mut after, b"a"), Ok(Some(value(2))));
}

#[test]
fn a_reader_of_a_commit_that_grew_the_file_reads_it_through_the_store_opened_before() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    rewrite(&mut hold, b"a", 1);
    let early = hold.read().expect("it starts");
    let len = machine.process().data().expect("it is there").len();
    // Enough rows that the file grows past what it held when the store was opened.
    let (_, ()) = hold
        .transact(|db| {
            for key in 0..2_000u32 {
                db.put(b"big", &key.to_be_bytes(), &[7; 300])?;
            }
            Ok(())
        })
        .expect("it is committed");
    assert!(machine.process().data().expect("it is there").len() > len, "the file grew");
    let mut late = hold.read().expect("it starts");
    let count = late.read(|db| {
        db.scan(At::Newest, b"big", &(std::ops::Bound::Unbounded, std::ops::Bound::Unbounded), false, usize::MAX)
            .map(|rows| rows.len())
    });
    assert_eq!(count, Ok(2_000));
    drop(early);
}

#[test]
fn a_damaged_page_refuses_the_reads_that_reach_it_and_no_others() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    rewrite(&mut hold, b"a", 1);
    rewrite(&mut hold, b"b", 2);
    let [leaf] = pages_of(&machine, 1)[..] else { panic!("one leaf holds the tree's rows") };
    write_wrong(&machine, leaf);
    let mut reader = hold.read().expect("it starts");
    let answer = get(&mut reader, b"a");
    assert!(damaged(&answer), "a live reader is answered the damage: {answer:?}");
    // Nothing is poisoned: the same reader, and the next, read what the damage does not reach.
    assert_eq!(get(&mut reader, b"b"), Ok(Some(value(2))));
    let mut next = hold.read().expect("it starts");
    assert_eq!(get(&mut next, b"b"), Ok(Some(value(2))));
    assert!(damaged(&get(&mut next, b"a")), "and is answered the damage where it reaches it");
}

#[test]
fn a_page_written_wrong_where_a_believed_number_was_used_again_is_summed_and_refused() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    // A few commits first, so that the tree's leaf is written at pages the commits before it freed, and not only at
    // the end of the file or at pages something else keeps.
    for n in 1..=3 {
        rewrite(&mut hold, b"a", n);
    }
    // A reader reads the tree, and the store believes its leaf by what it summed there.
    let mut reader = hold.read().expect("it starts");
    assert_eq!(get(&mut reader, b"a"), Ok(Some(value(3))));
    let believed = pages_of(&machine, 3);
    drop(reader);
    // Commits until one writes the tree's leaf at a number the store believed: free once nothing holds it.
    let mut used_again = None;
    for n in 4..60 {
        rewrite(&mut hold, b"a", n);
        if let Some(page) = pages_of(&machine, n).into_iter().find(|page| believed.contains(page)) {
            used_again = Some((n, page));
            break;
        }
    }
    let (n, page) = used_again.expect("a believed number is used again");
    write_wrong(&machine, page);
    let mut reader = hold.read().expect("it starts");
    let answer = get(&mut reader, b"a");
    assert!(damaged(&answer), "commit {n}'s leaf at page {page}, written wrong, is summed: {answer:?}");
}

/// A reader's tree reads through the store its hold's readers share, which is never written: a write begun in it, a
/// put, a commit, a follow to another commit and a space adopted are refused, and nothing panics. The reader reads on.
#[test]
fn a_readers_tree_refuses_what_would_write_its_store_and_reads_on() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    rewrite(&mut hold, b"a", 1);
    // What the newest commit says of the space, as its writer has it: a reader's tree has none of its own.
    let (_, space) = hold.transact(|db| db.space_of(At::Newest)).expect("it is committed");
    let space = space.expect("a commit says what the space is");
    let mut reader = hold.read().expect("it starts");
    let refused = reader.read(|db| {
        let seq = db.seq(At::Newest).expect("it is there");
        let root = db.root(At::Newest).expect("it is there").map(|root| (root.child, root.height));
        Ok([
            db.begin(),
            db.begin_as(seq),
            db.put(b"a", &[0], b"x").map(|_| ()),
            db.commit().map(|_| ()),
            db.follow(seq, root, Some(space)),
            db.follow(seq, root, None),
            db.adopt_space(space),
        ])
    });
    let reading = Err(tree::Error::Reading);
    let no_write = Err(tree::Error::NoWrite);
    assert_eq!(refused, Ok([reading, reading, no_write, no_write, reading, reading, reading]));
    assert_eq!(get(&mut reader, b"a"), Ok(Some(value(1))));
}
