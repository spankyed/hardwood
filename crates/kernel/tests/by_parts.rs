//! A get reads a leaf that is believed and is not kept by copies of what its search looks at (`docs/track.md`, R13):
//! the leaf's head and slots, the cells a search of them looks at, and the cell found. It answers what a list of the
//! rows answers, of a tree whose leaves have prefixes, keys that go on elsewhere and values that lie elsewhere. A
//! walk reads such a leaf whole into bytes the reader has, and keeps none (R16).

use std::collections::BTreeMap;

use hardwood_format::leaf::Leaf;
use hardwood_kernel::commit::{Error, Hold};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::store;
use hardwood_kernel::system::{File, System};
use hardwood_kernel::tree::{self, At, Db, Layout};
use hardwood_sim::machine::{Machine, Name, Process};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;
const ROWS: u32 = 48_000;

type Rows = BTreeMap<Vec<u8>, Vec<u8>>;

/// The key of a row: every two hundred and eleventh goes on past what a cell holds of a key.
fn key(n: u32) -> Vec<u8> {
    let mut key = format!("row/{n:06}").into_bytes();
    if n.is_multiple_of(211) {
        key.extend([b'x'; 700]);
        key.extend(n.to_be_bytes());
    }
    key
}

/// The value of a row: a hundred bytes, and for every fifty-third what makes it too long for a cell.
fn value(n: u32) -> Vec<u8> {
    let mut value = n.to_be_bytes().to_vec();
    value.extend(vec![n as u8; if n.is_multiple_of(53) { 3_000 } else { 96 }]);
    value
}

/// A row of the second tree, whose rows are small: a leaf of it has some three hundred, so its slots go past what is
/// copied first of a leaf, and its cells lie nearer the page's end than what is copied first of a cell.
fn small(n: u32) -> (Vec<u8>, Vec<u8>) {
    (format!("s{n:05}").into_bytes(), vec![n as u8])
}

/// A database of two trees, the even rows of each, and a hold of it.
fn made(machine: &Machine) -> (Hold<Process>, [Rows; 2]) {
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let rows: Rows = (0..ROWS).step_by(2).map(|n| (key(n), value(n))).collect();
    let smalls: Rows = (0..ROWS).step_by(2).map(small).collect();
    hold.transact(|db| {
        for (tree, rows) in [(b"t", &rows), (b"s", &smalls)] {
            db.create_tree(tree, Layout::default())?;
            rows.iter().try_for_each(|(key, value)| db.put(tree, key, value).map(|_| ()))?;
        }
        Ok(())
    })
    .expect("it is committed");
    (hold, [rows, smalls])
}

/// What the gets of a pass cost: pages copied whole, and bytes copied out of the file.
type Cost = (u64, u64);

/// Every key of a tree got, those that are there and those that are not, in order or in an order that goes from leaf
/// to leaf, each answer held to the rows.
fn pass(
    tree: &mut Db<<Process as System>::File>,
    small_rows: bool,
    rows: &Rows,
    scattered: bool,
) -> Result<Cost, tree::Error> {
    let (pages, bytes) = (tree.store().pages_read(), tree.store().bytes_copied());
    for n in 0..ROWS {
        let n = if scattered { (n * 7_919 + 13) % ROWS } else { n };
        let (name, key) = if small_rows { (b"s", small(n).0) } else { (b"t", key(n)) };
        let got = tree.get(At::Newest, name, &key)?;
        assert_eq!(got.as_ref(), rows.get(&key), "row {n}, of small rows: {small_rows}, scattered: {scattered}");
    }
    Ok((tree.store().pages_read() - pages, tree.store().bytes_copied() - bytes))
}

/// A reader that holds its commit gets every key of both trees. First in order, which reads each leaf whole, sums it
/// and holds it to its structure, and copies nothing but whole pages: a leaf not yet believed is never read by
/// parts. Then in an order that goes from leaf to leaf, where a leaf that is not among those kept is not copied
/// whole again: a get copies under seven hundred bytes of the file where a page is four thousand, and under thirteen
/// hundred of a leaf of three hundred rows, whose slots alone are seven hundred, and answers as the rows do.
#[test]
fn a_get_of_a_leaf_believed_and_not_kept_copies_what_its_search_looks_at() {
    let machine = Machine::new();
    let (mut hold, [rows, smalls]) = made(&machine);
    let mut reader = hold.read().expect("it begins");
    let gets = u64::from(ROWS);
    // The tree of small rows first, so that the other's leaves push its leaves out of what is kept.
    for (small_rows, rows) in [(true, &smalls), (false, &rows)] {
        let (pages, bytes) = reader.read(|tree| pass(tree, small_rows, rows, false)).expect("it reads");
        // The catalog's leaf is believed by the time the second tree is looked for in it, and is read by parts.
        let in_parts = bytes - pages * u64::from(PAGE);
        assert!(in_parts == 0 || (!small_rows && in_parts < 1_000), "{in_parts} bytes of pages not yet believed");
        assert!(small_rows || pages > 600, "the tree is of {pages} pages, more than twice what a reader keeps");
    }
    for (small_rows, rows, most) in [(false, &rows, 700), (true, &smalls, 1_300)] {
        let (pages, bytes) = reader.read(|tree| pass(tree, small_rows, rows, true)).expect("it reads");
        assert!(pages < 40, "{pages} pages copied whole by {gets} gets of leaves believed");
        assert!(bytes < gets * most, "{bytes} bytes copied by {gets} gets, {pages} pages of them whole");
        assert!(bytes > gets * 100, "{bytes} bytes copied by {gets} gets: most leaves are not among those kept");
    }
}

/// A leaf read by parts and read again before another is, is read whole and kept, so that a leaf read again and
/// again is copied once: the third get of it copies nothing, nor does one after a get by parts of another leaf. A
/// get by parts copies whole only the branches over its leaf that are no longer kept.
#[test]
fn a_leaf_read_by_parts_and_read_again_is_read_whole_and_kept() {
    let machine = Machine::new();
    let (mut hold, [rows, _]) = made(&machine);
    let mut reader = hold.read().expect("it begins");
    reader.read(|tree| pass(tree, false, &rows, false)).expect("it reads");
    let costs = reader
        .read(|tree| {
            let mut costs = Vec::new();
            for n in [2, 2, 2, 20_000, 2] {
                let (pages, bytes) = (tree.store().pages_read(), tree.store().bytes_copied());
                assert_eq!(tree.get(At::Newest, b"t", &key(n))?.as_ref(), rows.get(&key(n)));
                costs.push((tree.store().pages_read() - pages, tree.store().bytes_copied() - bytes));
            }
            Ok(costs)
        })
        .expect("it reads");
    let by_parts = |(pages, bytes): Cost| pages <= 2 && (100..1_000).contains(&(bytes - pages * u64::from(PAGE)));
    assert!(by_parts(costs[0]), "the first get is by parts: {costs:?}");
    assert_eq!(costs[1], (1, u64::from(PAGE)), "the second reads the leaf whole: {costs:?}");
    assert_eq!(costs[2], (0, 0), "the third finds it kept: {costs:?}");
    assert!(by_parts(costs[3]), "another leaf is read by parts: {costs:?}");
    assert_eq!(costs[4], (0, 0), "and the first is still kept: {costs:?}");
}

/// A tree that is not a slot-holding reader's reads no leaf by parts: the hold's own tree, which a writer's reads go
/// through, copies whole pages whatever it believes.
#[test]
fn a_tree_not_told_to_reads_no_leaf_by_parts() {
    let machine = Machine::new();
    let (mut hold, [rows, _]) = made(&machine);
    for scattered in [false, true] {
        let (pages, bytes) = pass(hold.tree(), false, &rows, scattered).expect("it reads");
        assert_eq!(bytes, pages * u64::from(PAGE), "scattered: {scattered}");
        assert!(pages > 600);
    }
    let (pages, bytes) = walked(hold.tree(), &rows, false).expect("it reads");
    assert_eq!(bytes, pages * u64::from(PAGE), "a walk");
    // Every leaf but the 256 the gets left kept: the branches over them are kept apart (R11) and not copied again.
    assert!(pages > 500, "a walk copied {pages} pages");
}

/// The page number of the one leaf of the data file that has `key`, and where in that page the key's cell begins.
fn leaf_with(data: &[u8], key: &[u8]) -> (usize, usize) {
    let mut found = Vec::new();
    for (number, page) in data.chunks(PAGE as usize).enumerate() {
        let Ok(leaf) = Leaf::open(page) else { continue };
        for nth in 0..leaf.len() {
            if leaf.cell(nth).is_ok_and(|cell| [leaf.prefix(), cell.key.here].concat() == key) {
                found.push((number, leaf.begins(nth).expect("its cell was read")));
            }
        }
    }
    assert_eq!(found.len(), 1, "one leaf has the key");
    found[0]
}

/// A leaf's page that is no longer what its parent has is not read by parts: what the page begins with is read
/// first and held to the parent, and the read then goes as a whole read does, which says the page is not the child.
/// And a leaf whose page begins as its parent has it and has changed after that, which a writer that writes a page
/// once never does, is answered with a refusal and not a panic, where a cell says it goes on past the page: its key
/// first, then its value, then its value by a length a cell may have.
#[test]
fn a_leaf_that_changed_since_it_was_believed_is_refused_as_a_whole_read_refuses_it() {
    let size = PAGE as usize;
    for change in 0..4 {
        let machine = Machine::new();
        let (mut hold, [rows, _]) = made(&machine);
        let mut reader = hold.read().expect("it begins");
        reader.read(|tree| pass(tree, false, &rows, false)).expect("it reads");
        let data = machine.bytes(Name::Data).expect("it is there");
        let ((page, begins), (other, _)) = (leaf_with(&data, &key(2)), leaf_with(&data, &key(20_000)));
        assert_ne!(page, other);
        let mut file = machine.process().data().expect("it opens");
        let at = (page * size) as u64;
        match change {
            // Another leaf's page, whole, where the leaf was.
            0 => file.write(at, &data[other * size..(other + 1) * size]).expect("it is written"),
            // The cell's key said to be longer than a page, then its value.
            1 => file.write(at + begins as u64 + 1, &[0xff, 0xff]).expect("it is written"),
            2 => file.write(at + begins as u64 + 3, &[0xff, 0xff]).expect("it is written"),
            // Its value said to be as long as a cell may hold, which from where this cell lies is past the page.
            _ => {
                assert!(begins + 1_024 > size, "the cell lies within a value's length of the page's end");
                file.write(at + begins as u64 + 3, &1_024_u16.to_le_bytes()).expect("it is written");
            }
        }
        // A walk over the leaf is refused as a get of it is, and gives no row of the page that is there now.
        let walk = reader.read(|tree| {
            let from = (std::ops::Bound::Included(key(2)), std::ops::Bound::Included(key(4)));
            let mut given = Vec::new();
            tree.scan_with(At::Newest, b"t", &from, false, &mut |key, _| {
                given.push(key.to_vec());
                true
            })
            .map(|()| given)
        });
        match change {
            0 => assert!(
                matches!(walk, Err(Error::Tree(tree::Error::Store(store::Error::NotTheChild { .. })))),
                "{walk:?}"
            ),
            _ => assert!(matches!(walk, Err(Error::Tree(_))), "change {change}: {walk:?}"),
        }
        let got = reader.read(|tree| tree.get(At::Newest, b"t", &key(2)));
        match change {
            0 => assert!(
                matches!(got, Err(Error::Tree(tree::Error::Store(store::Error::NotTheChild { .. })))),
                "{got:?}"
            ),
            _ => assert!(matches!(got, Err(Error::Tree(_))), "change {change}: {got:?}"),
        }
    }
}

/// Every row of the first tree walked, forward or backward, each held to the rows: what the walk cost.
fn walked(tree: &mut Db<<Process as System>::File>, rows: &Rows, backward: bool) -> Result<Cost, tree::Error> {
    let (pages, bytes) = (tree.store().pages_read(), tree.store().bytes_copied());
    let mut expected: Box<dyn Iterator<Item = (&Vec<u8>, &Vec<u8>)>> =
        if backward { Box::new(rows.iter().rev()) } else { Box::new(rows.iter()) };
    let mut given = 0;
    let all = (std::ops::Bound::Unbounded, std::ops::Bound::Unbounded);
    tree.scan_with(At::Newest, b"t", &all, backward, &mut |key, value| {
        let row = expected.next().expect("no row is given past the last");
        assert_eq!((key, value), (row.0.as_slice(), row.1.as_slice()), "row {given}, backward: {backward}");
        given += 1;
        true
    })?;
    assert_eq!(given, rows.len());
    Ok((tree.store().pages_read() - pages, tree.store().bytes_copied() - bytes))
}

/// A walk by a reader that holds its commit reads a leaf it has held whole and does not keep into bytes the reader
/// has, and keeps none: no page is read to be kept where one was for every leaf, a leaf's bytes are copied once,
/// and a leaf that was kept before the walk is kept after it, where the walk's leaves pushed it out. A walk of
/// leaves not yet held reads each whole, as a get does.
#[test]
fn a_walk_reads_a_leaf_held_and_not_kept_into_the_reader_s_bytes_and_keeps_none() {
    let machine = Machine::new();
    let (mut hold, [rows, _]) = made(&machine);
    let mut reader = hold.read().expect("it begins");
    let page = u64::from(PAGE);
    let (first, bytes) = reader.read(|tree| walked(tree, &rows, false)).expect("it reads");
    assert!(first > 600, "the tree is of {first} pages, more than twice what a reader keeps");
    assert_eq!(bytes, first * page, "a leaf not yet held is read whole, to be summed and held");
    for backward in [false, true] {
        let (pages, bytes) = reader.read(|tree| walked(tree, &rows, backward)).expect("it reads");
        assert!(pages < 16, "{pages} pages read to be kept by a walk of leaves held, of {first}");
        // The leaves the reader keeps, some two hundred and fifty, are walked where they are kept; every other
        // is copied once, whole.
        let in_parts = bytes - pages * page;
        assert_eq!(in_parts % page, 0, "{in_parts} bytes: a leaf is copied whole, once");
        assert!(in_parts >= (first - 300) * page, "{in_parts} bytes copied by a walk of {first} pages");
        assert!(in_parts <= (first - 200) * page, "{in_parts} bytes copied: a leaf that is kept is not copied");
    }
    // A walk stopped in a leaf read so is given no row after, of that leaf or of the next.
    let stopped = reader
        .read(|tree| {
            let before = (tree.store().pages_read(), tree.store().bytes_copied());
            let from = (std::ops::Bound::Included(key(20_000)), std::ops::Bound::Unbounded);
            let mut given = 0;
            tree.scan_with(At::Newest, b"t", &from, false, &mut |_, _| {
                given += 1;
                given < 3
            })?;
            Ok((given, tree.store().pages_read() - before.0, tree.store().bytes_copied() - before.1))
        })
        .expect("it reads");
    // The leaf the range starts in, and the one before it where the start is the first key of its leaf.
    assert_eq!((stopped.0, stopped.1), (3, 0), "rows given, and pages read to be kept");
    assert!(stopped.2 == page || stopped.2 == 2 * page, "{} bytes copied by a walk of three rows", stopped.2);
    // A leaf kept before a walk is kept after it.
    let costs = reader
        .read(|tree| {
            let mut costs = Vec::new();
            for walk in [false, false, true, false] {
                let before = (tree.store().pages_read(), tree.store().bytes_copied());
                if walk {
                    walked(tree, &rows, false)?;
                } else {
                    assert_eq!(tree.get(At::Newest, b"t", &key(2))?.as_ref(), rows.get(&key(2)));
                    costs.push((tree.store().pages_read() - before.0, tree.store().bytes_copied() - before.1));
                }
            }
            Ok(costs)
        })
        .expect("it reads");
    assert_eq!(costs[1].0, 1, "the second get reads the leaf whole and keeps it: {costs:?}");
    assert_eq!(costs[2], (0, 0), "and it is kept after a walk of every leaf: {costs:?}");
}
