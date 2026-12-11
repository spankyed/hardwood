//! A get reads a leaf that is believed and is not kept by copies of what its search looks at (`docs/track.md`, R13):
//! the leaf's head and slots, the cells a search of them looks at, and the cell found. It answers what a list of the
//! rows answers, of a tree whose leaves have prefixes, keys that go on elsewhere and values that lie elsewhere.

use std::collections::BTreeMap;

use hardwood_kernel::commit::Hold;
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::tree::{At, Layout};
use hardwood_sim::machine::{Machine, Process};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;
const ROWS: u32 = 24_000;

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

/// A database of one tree, the even rows of it, and a hold of it.
fn made(machine: &Machine) -> (Hold<Process>, Rows) {
    let mut hold = Hold::make(machine.process(), PAGE, WHICH, LEAST, 1).expect("it is made");
    let rows: Rows = (0..ROWS).step_by(2).map(|n| (key(n), value(n))).collect();
    hold.transact(|db| {
        db.create_tree(b"t", Layout::default())?;
        rows.iter().try_for_each(|(key, value)| db.put(b"t", key, value).map(|_| ()))
    })
    .expect("it is committed");
    (hold, rows)
}

/// Every row in an order that goes from leaf to leaf: no two that follow each other lie in one.
fn scattered() -> impl Iterator<Item = u32> {
    (0..ROWS).map(|n| (n * 7_919 + 13) % ROWS)
}

/// A reader that holds its commit gets every key, those that are there and those that are not, in an order that goes
/// from leaf to leaf, twice. The first time each leaf is read whole, summed and held to its structure. The second,
/// a leaf that is not among those kept is not copied whole: a get copies under a kilobyte of the file, where a page
/// is four, and answers as the rows do.
#[test]
fn a_get_of_a_leaf_believed_and_not_kept_copies_what_its_search_looks_at() {
    let machine = Machine::new();
    let (mut hold, rows) = made(&machine);
    let mut reader = hold.read().expect("it begins");
    let mut pass = |what: &str| {
        reader
            .read(|tree| {
                let (pages, bytes) = (tree.store().pages_read(), tree.store().bytes_copied());
                for n in scattered() {
                    let got = tree.get(At::Newest, b"t", &key(n))?;
                    assert_eq!(got.as_ref(), rows.get(&key(n)), "row {n}, {what}");
                }
                Ok((tree.store().pages_read() - pages, tree.store().bytes_copied() - bytes))
            })
            .expect("it reads")
    };
    let (pages, bytes) = pass("each leaf read for the first time");
    assert_eq!(bytes, pages * u64::from(PAGE), "a page not yet believed is copied whole");
    let (pages, bytes) = pass("each leaf believed");
    let gets = u64::from(ROWS);
    assert!(bytes < gets * 1_000, "{bytes} bytes copied by {gets} gets, {pages} pages of them whole");
}
