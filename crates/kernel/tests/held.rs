//! A page is held to its structure once for as long as it is believed (`docs/track.md`, R3): the pass over its every
//! cell that a search in a page's bytes makes first, so that the page is refused where turning it into rows refuses
//! it, is made when the page is first searched as its parent has it and not again, however many keys are looked for
//! in it. A page written again is another page, and is held again.

use crate::between;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use hardwood_kernel::commit::{Error, Hold};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::System;
use hardwood_kernel::tree::At;
use hardwood_sim::machine::{Machine, Name, Process};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;
const ROWS: u32 = 2_000;

fn key(n: u32) -> Vec<u8> {
    format!("k{n:06}").into_bytes()
}

/// Every row looked for by a process that did not write it, and so reads it in its pages: what it holds of
/// structures after, and of pages copied out.
fn looked(hold: &mut Hold<Process>, with: u8) -> (u64, u64) {
    hold.catch_up().expect("it follows");
    for n in 0..ROWS {
        let got = hold.tree().get(At::Newest, b"t", &key(n)).expect("it is read");
        assert_eq!(got, Some(vec![if n == 7 { with } else { 1 }; 40]), "row {n}");
    }
    let store = hold.tree().store();
    (store.structures_held(), store.pages_read())
}

#[test]
fn a_page_is_held_to_its_structure_once_however_many_keys_are_looked_for_in_it() {
    let machine = Machine::new();
    let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    writer
        .transact(|db| {
            for n in 0..ROWS {
                db.put(b"t", &key(n), &[1; 40])?;
            }
            Ok(())
        })
        .expect("it is committed");
    let mut reader = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
    let before = reader.tree().store().structures_held();
    let (first, read) = looked(&mut reader, 1);
    // Two thousand rows of some fifty bytes are thirty leaves or so under a branch: each held once, where each key
    // looked for searched two pages.
    let pages = first - before;
    assert!((20..=60).contains(&pages), "{pages} pages held to their structure for {ROWS} keys");
    assert!(pages <= read, "{pages} held of {read} read: a page is held no more often than it is read and summed");
    // Looked for again, nothing is held again: what is believed of each page is what was held.
    let (second, _) = looked(&mut reader, 1);
    assert_eq!(second, first, "a page believed was held to its structure again");
    // One row put over: its leaf and what is above it are written again, other pages, and are held once each. No
    // page that was not written is.
    writer.transact(|db| db.put(b"t", &key(7), &[2; 40]).map(|_| ())).expect("it is committed");
    let (third, _) = looked(&mut reader, 2);
    let again = third - second;
    assert!((1..=4).contains(&again), "{again} pages held after one row changed");
    let (fourth, _) = looked(&mut reader, 2);
    assert_eq!(fourth, third);
}

/// A page a store laid and wrote is not held to its structure again by that store (W26): the file is read and
/// summed, and where the sum and the stamp are those of the bytes it laid, the pass over every cell is spared.
#[test]
fn a_store_holds_no_page_it_laid_to_its_structure_again() {
    let machine = Machine::new();
    let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    writer
        .transact(|db| {
            for n in 0..ROWS {
                db.put(b"t", &key(n), &[1; 40])?;
            }
            Ok(())
        })
        .expect("it is committed");
    let (held, read, spared) = {
        let store = writer.tree().store();
        (store.structures_held(), store.pages_read(), store.structures_spared())
    };
    for n in 0..ROWS {
        assert_eq!(writer.tree().get(At::Newest, b"t", &key(n)), Ok(Some(vec![1; 40])), "row {n}");
    }
    let store = writer.tree().store();
    // Every page of the tree is copied out of the file and summed, as a page nothing is believed of is.
    let pages = store.pages_read() - read;
    assert!((20..=60).contains(&pages), "{pages} pages read for {ROWS} keys");
    assert_eq!(store.structures_held(), held, "a page the store laid was held to its structure again");
    assert_eq!(store.structures_spared() - spared, pages, "each page read was spared the pass once");
    // Another process reads the same pages and holds each to its structure: nothing is noted of what it did not lay.
    let mut reader = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
    let before = reader.tree().store().structures_held();
    let (after, _) = looked(&mut reader, 1);
    assert!((20..=60).contains(&(after - before)), "{} pages held by a store that laid none", after - before);
    assert_eq!(reader.tree().store().structures_spared(), 0, "a store that laid nothing was spared a pass");
}

/// A snapshot's begin reads the catalog's root where it lies (R5): the page is held to its structure by the begin,
/// once for as long as the store believes it, and not turned into rows at each. And a snapshot searches the catalog
/// once for each name it reads under, not once a read (R6): a name that is not there is found not to be once, too.
#[test]
fn a_snapshot_reads_the_root_where_it_lies_and_finds_each_tree_once() {
    let machine = Machine::new();
    let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    writer
        .transact(|db| {
            for n in 0..ROWS {
                db.put(b"t", &key(n), &[1; 40])?;
            }
            db.put(b"u", b"one", b"1").map(|_| ())
        })
        .expect("it is committed");
    let mut hold = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
    // A begin with no read after it: the root was held to its structure by the begin.
    let mut first = hold.read().expect("it begins");
    let (held, read) =
        first.read(|tree| Ok((tree.store().structures_held(), tree.store().pages_read()))).expect("it reads");
    assert_eq!(held, 1, "the root is held to its structure as a snapshot begins");
    // Another begun beside it has no tree left for it, and reads the root: summed, since nothing names its
    // checksum, and held to nothing again.
    let mut second = hold.read().expect("it begins");
    let (again, read_again) =
        second.read(|tree| Ok((tree.store().structures_held(), tree.store().pages_read()))).expect("it reads");
    assert_eq!((again, read_again), (held, read + 1), "a root believed was held again, or not read once");
    drop(first);
    // Each name is searched for once, however many reads are under it, there or not.
    let searched = second
        .read(|tree| {
            for n in 0..50 {
                assert_eq!(tree.get(At::Newest, b"t", &key(n))?, Some(vec![1; 40]));
                assert_eq!(tree.get(At::Newest, b"u", b"one")?, Some(b"1".to_vec()));
                assert_eq!(tree.get(At::Newest, b"none", b"one")?, None);
            }
            Ok(tree.catalog_searches())
        })
        .expect("it reads");
    assert_eq!(searched, 3, "{searched} searches of the catalog for three names");
    drop(second);
    // A commit later, a snapshot has another catalog, and what was found in the one before is not what it reads.
    writer.transact(|db| db.put(b"u", b"one", b"2").map(|_| ())).expect("it is committed");
    let mut third = hold.read().expect("it begins");
    let got = third.read(|tree| tree.get(At::Newest, b"u", b"one")).expect("it reads");
    assert_eq!(got, Some(b"2".to_vec()));
    // And one tree handle that goes from a commit to the next, the writer's own, reads the next's catalog: what it
    // found in the one before is not kept past it.
    assert_eq!(writer.tree().get(At::Newest, b"u", b"one"), Ok(Some(b"2".to_vec())));
    writer.transact(|db| db.put(b"u", b"one", b"3").map(|_| ())).expect("it is committed");
    assert_eq!(writer.tree().get(At::Newest, b"u", b"one"), Ok(Some(b"3".to_vec())));
    writer.transact(|db| db.drop_tree(b"u").map(|_| ())).expect("it is committed");
    assert_eq!(writer.tree().get(At::Newest, b"u", b"one"), Ok(None));
}

/// A reader begins with the pages the reader before it kept (R7): a snapshot of a later commit that reads what the
/// one before read copies only what that commit wrote out of the file, its root first, which nothing names.
#[test]
fn a_snapshot_begins_with_the_pages_the_one_before_it_kept() {
    let machine = Machine::new();
    let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    writer
        .transact(|db| {
            for n in 0..ROWS {
                db.put(b"t", &key(n), &[1; 40])?;
            }
            Ok(())
        })
        .expect("it is committed");
    let mut hold = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
    let read = |hold: &mut Hold<Process>| {
        let mut reader = hold.read().expect("it begins");
        reader
            .read(|tree| {
                assert_eq!(tree.get(At::Newest, b"t", &key(1234))?, Some(vec![1; 40]));
                Ok(tree.store().pages_read())
            })
            .expect("it reads")
    };
    let first = read(&mut hold);
    assert!(first >= 3, "{first} pages for a root, a tree's root and a leaf");
    // Another commit, so that the next snapshot is of another tree: it reads that commit's pages, and of the rest
    // of the tree it has what the one before it kept.
    writer.transact(|db| db.put(b"t", &key(7), &[1; 40]).map(|_| ())).expect("it is committed");
    let second = read(&mut hold);
    assert_eq!(
        second,
        first + 2,
        "a snapshot after another read {} pages from the file, not its root and the tree's, which that commit wrote",
        second - first
    );
    // Two readers at once: the second has no pages left for it, and reads its own; nothing is shared between them.
    let mut one = hold.read().expect("it begins");
    let mut other = hold.read().expect("it begins");
    let get = |tree: &mut hardwood_kernel::tree::Db<_>| tree.get(At::Newest, b"t", &key(1234));
    assert_eq!(one.read(get), Ok(Some(vec![1; 40])));
    assert_eq!(other.read(get), Ok(Some(vec![1; 40])));
}

/// A commit's root is read from the file at every begin, whatever was kept at its number: a number is used again, and
/// the page kept there is then an earlier commit's root, whole and summed, which nothing but the file tells from the
/// newest. Commits are made until a root lies at a number an earlier root a reader kept lay at.
#[test]
fn a_root_at_a_number_used_again_is_read_from_the_file_and_not_from_what_was_kept() {
    let machine = Machine::new();
    let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let mut hold = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
    let mut kept_at = std::collections::BTreeSet::new();
    let mut again = 0;
    for n in 0..400u32 {
        writer.transact(|db| db.put(b"t", b"k", &n.to_le_bytes()).map(|_| ())).expect("it is committed");
        if n % 8 == 7 {
            writer.checkpoint().expect("a checkpoint");
        }
        let root = writer.tree().root(At::Newest).expect("it is read").expect("there is a tree").child.page;
        again += u32::from(!kept_at.insert(root));
        let mut reader = hold.read().expect("it begins");
        assert_eq!(reader.read(|tree| tree.get(At::Newest, b"t", b"k")), Ok(Some(n.to_le_bytes().to_vec())), "at {n}");
    }
    assert!(again > 0, "no root lay at a number an earlier root lay at: the case was not met");
}

/// The figure written before it was read: over a tree of more leaves than a reader keeps pages, a get copies no
/// more than its leaf out of the file once every branch has been read. A reader keeps its branches apart from its
/// leaves, each to its own bound (R11): kept together, in the order they were brought in, the leaves of a wide
/// tree push its branches out and a get copies a branch again, 2.06 pages a get over a million rows where 1.0 is
/// the leaf.
///
/// The reader holds its commit, so a leaf it has held whole and let go is read by parts (R13) and is no page
/// copied: what says its leaves were let go is the bytes the gets copy, some of a leaf each and none of a branch.
#[test]
fn a_get_over_a_tree_wider_than_what_is_kept_copies_its_leaf_and_no_branch() {
    const WIDE: u32 = 40_000;
    const GETS: u32 = 2_000;
    let machine = Machine::new();
    let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    for chunk in 0..4 {
        writer
            .transact(|db| {
                for n in chunk * (WIDE / 4)..(chunk + 1) * (WIDE / 4) {
                    db.put(b"t", &key(n), &[1; 100])?;
                }
                Ok(())
            })
            .expect("it is committed");
    }
    let mut hold = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
    let mut reader = hold.read().expect("it begins");
    let (leaves, copied, bytes) = reader
        .read(|tree| {
            // Every key once, in order: every leaf and every branch is read, and believed.
            for n in 0..WIDE {
                assert_eq!(tree.get(At::Newest, b"t", &key(n))?, Some(vec![1; 100]));
            }
            let leaves = tree.store().pages_read();
            // Then keys far from one another, each in a leaf long since let go.
            let before = (tree.store().pages_read(), tree.store().bytes_copied());
            for i in 0..GETS {
                let n = (i * 7_919 + 13) % WIDE;
                assert_eq!(tree.get(At::Newest, b"t", &key(n))?, Some(vec![1; 100]));
            }
            Ok((leaves, tree.store().pages_read() - before.0, tree.store().bytes_copied() - before.1))
        })
        .expect("it reads");
    assert!(leaves > 600, "the tree has more leaves than a reader keeps: {leaves} pages were read to pass over it");
    assert!(copied <= u64::from(GETS), "{GETS} gets copied {copied} pages: more than a leaf each");
    let page = u64::from(PAGE);
    assert!(bytes <= u64::from(GETS) * page, "{GETS} gets copied {bytes} bytes: more than a leaf each");
    assert!(
        bytes >= u64::from(GETS) * 3 / 4 * 256,
        "{GETS} gets copied {bytes} bytes, {copied} pages whole: their leaves were not let go"
    );
    assert!(copied * 20 <= u64::from(GETS), "{GETS} gets copied {copied} pages whole: a branch among them");
}

/// A reader keeps more branches than leaves: over a tree of more branches than it keeps leaves, a get still copies
/// its leaf and no branch. Kept to as many branches as leaves, the same gets copy a branch for every one not
/// kept, which is what says the tree is that wide: 1.38 pages a get over a million rows, where the leaf is one.
///
/// The reader holds its commit, so the leaves are read by parts (R13) and the pages counted here, copied whole, are
/// the branches: next to none as a database keeps them, and one for every few gets kept to 256.
#[test]
fn a_reader_keeps_the_branches_of_a_tree_of_more_branches_than_it_keeps_leaves() {
    const WIDE: u32 = 90_000;
    const GETS: u32 = 3_000;
    let machine = Machine::new();
    let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    for chunk in 0..30 {
        writer
            .transact(|db| {
                for n in chunk * (WIDE / 30)..(chunk + 1) * (WIDE / 30) {
                    db.put(b"t", &key(n), &[1; 900])?;
                }
                Ok(())
            })
            .expect("it is committed");
    }
    let mut hold = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
    let mut reader = hold.read().expect("it begins");
    fn copied<F: hardwood_kernel::system::File>(
        tree: &mut hardwood_kernel::tree::Db<F>,
    ) -> Result<u64, hardwood_kernel::tree::Error> {
        // Every key once, in order: every branch is read. Then keys far from one another.
        for n in 0..WIDE {
            assert!(tree.get(At::Newest, b"t", &key(n))?.is_some());
        }
        let before = tree.store().pages_read();
        for i in 0..GETS {
            let n = (i * 7_919 + 13) % WIDE;
            assert!(tree.get(At::Newest, b"t", &key(n))?.is_some());
        }
        Ok(tree.store().pages_read() - before)
    }
    let as_kept = reader.read(copied).expect("it reads");
    assert!(as_kept * 20 <= u64::from(GETS), "{GETS} gets copied {as_kept} pages whole: a branch among them");
    let narrow = reader
        .read(|tree| {
            tree.keep_pages(256);
            copied(tree)
        })
        .expect("it reads");
    assert!(
        narrow > u64::from(GETS) / 5,
        "{GETS} gets copied {narrow} pages whole keeping 256 branches: the tree has no more branches than that"
    );
}

/// A row looked for in a snapshot of its own: what it is, how many pages the reading store has copied out of the
/// file by the end of it, and the commit the snapshot was of.
fn got(hold: &mut Hold<Process>, n: u32) -> (Option<Vec<u8>>, u64, hardwood_format::seq::Seq) {
    let mut reader = hold.read().expect("it begins");
    let seq = reader.seq();
    let (value, pages) = reader
        .read(|tree| {
            assert_eq!(tree.newest(), 1, "a reader's tree knows its own commit and no other");
            Ok((tree.get(At::Newest, b"t", &key(n))?, tree.store().pages_read()))
        })
        .expect("it reads");
    (value, pages, seq)
}

/// A snapshot begun at the commit the one before it read is that one's tree, whole (R12): no page is copied out
/// of the file for it, its root least of all. A commit is one tree, and the slot the snapshot holds keeps every
/// page of it. A snapshot of another commit reads that commit's root from the file, as it always did, and reads
/// what that commit wrote.
#[test]
fn a_snapshot_begun_at_the_commit_the_one_before_it_read_copies_no_page() {
    let machine = Machine::new();
    let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let row = |writer: &mut Hold<Process>, n: u32, with: u8| {
        writer.transact(|db| db.put(b"t", &key(n), &[with; 40]).map(|_| ())).expect("it is committed").0
    };
    for n in 0..ROWS {
        row(&mut writer, n, 1);
    }
    let mut hold = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
    let (value, first, seq) = got(&mut hold, 1234);
    assert_eq!(value, Some(vec![1; 40]));
    for _ in 0..3 {
        assert_eq!(got(&mut hold, 1234), (Some(vec![1; 40]), first, seq), "the same commit, and no page copied");
    }
    // Another commit: the next snapshot is of it, and reads its root and what it wrote.
    let next = row(&mut writer, 1234, 2);
    let (value, second, at) = got(&mut hold, 1234);
    assert_eq!((value, at), (Some(vec![2; 40]), next));
    assert!(second > first, "the root of another commit is read from the file");
    assert_eq!(got(&mut hold, 1234), (Some(vec![2; 40]), second, next), "and the one after is that commit's, whole");
    // Two snapshots at once: the second has no tree left for it and reads its own, and both read right.
    let mut one = hold.read().expect("it begins");
    let mut other = hold.read().expect("it begins");
    let get = |tree: &mut hardwood_kernel::tree::Db<_>| tree.get(At::Newest, b"t", &key(1234));
    assert_eq!(other.read(get), Ok(Some(vec![2; 40])));
    assert_eq!(one.read(get), Ok(Some(vec![2; 40])));
    drop((one, other));
    assert_eq!(got(&mut hold, 1234).0, Some(vec![2; 40]));
}

/// A tree is the next snapshot's only where its commit was said committed when it was read. A root is named
/// before its commit is said, so a snapshot may read the root of a commit newer than the number its slot holds;
/// the next snapshot, which holds that newer number, reads its root from the file.
#[test]
fn a_tree_of_a_commit_newer_than_its_slot_held_is_not_the_next_snapshot_s() {
    let machine = Machine::new();
    let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let row = |writer: &mut Hold<Process>, with: u8| {
        writer.transact(|db| db.put(b"t", &key(1), &[with; 40]).map(|_| ())).expect("it is committed").0
    };
    let (earlier, later) = (row(&mut writer, 1), row(&mut writer, 2));
    let mut hold = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it joins");
    // As a writer between naming the later commit's root and saying it committed.
    hold.lock_file().store_committed(earlier);
    let mut reader = hold.read().expect("it begins");
    assert_eq!((reader.held(), reader.seq()), (earlier, later));
    let (value, pages) =
        reader.read(|tree| Ok((tree.get(At::Newest, b"t", &key(1))?, tree.store().pages_read()))).expect("it reads");
    assert_eq!(value, Some(vec![2; 40]));
    drop(reader);
    hold.lock_file().store_committed(later);
    let (value, after, seq) = got(&mut hold, 1);
    assert_eq!((value, seq), (Some(vec![2; 40]), later));
    assert_eq!(after, pages + 1, "its root is read from the file, and nothing else");
    assert_eq!(got(&mut hold, 1), (Some(vec![2; 40]), after, later), "and the one after is its tree, whole");
}

/// A tree left under one session is not a snapshot's under the next: a process that recovers reads through a
/// store of the session it recovered into, from the file.
#[test]
fn a_tree_left_before_a_recovery_is_not_a_snapshot_s_after_it() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    hold.transact(|db| (0..ROWS).try_for_each(|n| db.put(b"t", &key(n), &[1; 40]).map(|_| ())))
        .expect("it is committed");
    hold.sync().expect("it is synced");
    hold.transact(|db| db.put(b"t", &key(1), &[2; 40]).map(|_| ())).expect("it is committed");
    // Every row read through the reading store, which has then copied many pages; and a tree is left.
    let mut reader = hold.read().expect("it begins");
    let before = reader
        .read(|tree| {
            for n in 0..ROWS {
                tree.get(At::Newest, b"t", &key(n))?;
            }
            Ok(tree.store().pages_read())
        })
        .expect("it reads");
    drop(reader);
    assert!(before > 20, "{before} pages were copied for every row");
    machine.refuse_next_sync(Name::Segment(hold.journal().tail().segment));
    assert_eq!(hold.sync(), Err(Error::Poisoned));
    hold.recover().expect("it recovers");
    let (value, after, _) = got(&mut hold, 1);
    assert!(value.is_some());
    assert!(after < before, "{after} pages copied by a store that had copied {before}: it is the one from before");
}

/// The tree left is not taken once the committed number has moved on from its commit, though the slot comes to
/// hold that commit: a begin loads the number again once its slot holds, and reads the root from the file if it
/// has moved. Another process commits before each call a begin makes, one call at a run. Where it commits after
/// the begin loaded the number and before it loads it again, the slot holds the earlier commit, by the begin's own
/// swap or given by the writer that found it pending, and the snapshot is of the later one.
///
/// What this holds is that the number is loaded again and what is done when it has moved. That a tree taken
/// without the second load can be one whose pages are used again under it is an order of two processes each
/// stopped between two words, which no check here makes: `crates/models/src/reclaim.rs` owes it.
#[test]
fn a_tree_left_is_not_taken_once_the_committed_number_has_moved() {
    let (mut took, mut declined, mut loaded_later) = (0, 0, 0);
    for call in 0.. {
        let machine = Machine::new();
        let mut writer = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
        let row = |writer: &mut Hold<Process>, with: u8| {
            writer.transact(|db| db.put(b"t", &key(1), &[with; 40]).map(|_| ())).expect("it is committed").0
        };
        let earlier = row(&mut writer, 1);
        let process = between::process(&machine);
        let me = process.me();
        let mut hold = Hold::join(process, WHICH, LEAST, 1).expect("it joins");
        // A snapshot of the earlier commit, which leaves its tree.
        assert_eq!(got(&mut hold, 1).2, earlier);
        let later: Rc<Cell<Option<hardwood_format::seq::Seq>>> = Rc::default();
        let (writer, said) = (Rc::new(RefCell::new(writer)), Rc::clone(&later));
        let mut begun = None;
        let more = between::between(
            me,
            call,
            move || said.set(Some(row(&mut writer.borrow_mut(), 2))),
            || begun = Some(hold.read()),
        );
        let mut reader = begun.expect("it ran").expect("it begins");
        let (held, seq) = (reader.held(), reader.seq());
        let value = reader.read(|tree| tree.get(At::Newest, b"t", &key(1))).expect("it reads");
        // Whichever commit it is of, it reads that commit.
        assert_eq!(value, Some(vec![if seq == earlier { 1 } else { 2 }; 40]), "call {call}: {held:?}, {seq:?}");
        match later.get() {
            // The other process committed after every call of the begin: the tree left was taken.
            None => assert_eq!((held, seq), (earlier, earlier), "call {call}"),
            Some(later) if held == later => loaded_later += 1,
            Some(later) if seq == later => declined += 1,
            Some(_) => took += 1,
        }
        if !more {
            break;
        }
    }
    assert!(loaded_later > 0, "no begin loaded the later number");
    assert!(declined > 0, "no begin whose slot held the earlier commit read the later: {took} took the tree left");
    assert!(took > 0, "no begin took the tree left with the later commit made after it looked again");
}
