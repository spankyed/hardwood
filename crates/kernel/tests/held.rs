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
