//! A page is held to its structure once for as long as it is believed (`docs/track.md`, R3): the pass over its every
//! cell that a search in a page's bytes makes first, so that the page is refused where turning it into rows refuses
//! it, is made when the page is first searched as its parent has it and not again, however many keys are looked for
//! in it. A page written again is another page, and is held again.

use hardwood_kernel::commit::Hold;
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::tree::At;
use hardwood_sim::machine::{Machine, Process};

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
    drop(first);
    // Begun again, the root is read and summed, since nothing names its checksum, and held to nothing again.
    let mut second = hold.read().expect("it begins");
    let (again, read_again) =
        second.read(|tree| Ok((tree.store().structures_held(), tree.store().pages_read()))).expect("it reads");
    assert_eq!((again, read_again), (held, read + 1), "a root believed was held again, or not read once");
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

/// A reader begins with the pages the reader before it kept (R7): a snapshot that reads what the one before read
/// copies only the commit's root out of the file, which nothing names and is read every time.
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
    let second = read(&mut hold);
    assert_eq!(
        second,
        first + 1,
        "a snapshot after another read {} pages from the file, not its root alone",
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
    let (leaves, copied) = reader
        .read(|tree| {
            // Every key once, in order: every leaf and every branch is read, and believed.
            for n in 0..WIDE {
                assert_eq!(tree.get(At::Newest, b"t", &key(n))?, Some(vec![1; 100]));
            }
            let leaves = tree.store().pages_read();
            // Then keys far from one another, each in a leaf long since let go.
            let before = tree.store().pages_read();
            for i in 0..GETS {
                let n = (i * 7_919 + 13) % WIDE;
                assert_eq!(tree.get(At::Newest, b"t", &key(n))?, Some(vec![1; 100]));
            }
            Ok((leaves, tree.store().pages_read() - before))
        })
        .expect("it reads");
    assert!(leaves > 600, "the tree has more leaves than a reader keeps: {leaves} pages were read to pass over it");
    assert!(copied <= u64::from(GETS), "{GETS} gets copied {copied} pages: more than a leaf each");
    assert!(copied >= u64::from(GETS) * 3 / 4, "{GETS} gets copied {copied} pages: their leaves were not let go");
}

/// A reader keeps more branches than leaves: over a tree of more branches than it keeps leaves, a get still copies
/// its leaf and no branch. Kept to as many branches as leaves, the same gets copy a branch for every one not
/// kept, which is what says the tree is that wide: 1.38 pages a get over a million rows, where the leaf is one.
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
    assert!(as_kept <= u64::from(GETS), "{GETS} gets copied {as_kept} pages: more than a leaf each");
    let narrow = reader
        .read(|tree| {
            tree.keep_pages(256);
            copied(tree)
        })
        .expect("it reads");
    assert!(
        narrow > u64::from(GETS) * 11 / 10,
        "{GETS} gets copied {narrow} pages keeping 256 branches: the tree has no more branches than that"
    );
}
