//! A write with an operation no journal record holds is refused as too large at its commit, whole: an operation whose
//! key alone no record holds, or a put of a value a cell holds beside a key that with it no record holds, since only a
//! value longer than a cell holds may lie in pages of its own and be linked. Nothing of the write is committed, before
//! or after a restart, the pages a long value of it was linked from are somebody's again, and the next write commits.
//! A put of a value a byte longer than a cell holds beside the same key is linked and committed: the line is where a
//! cell ends, at every page size the format allows.

use std::collections::{BTreeMap, BTreeSet};

use hardwood_checks::Drawn;
use hardwood_checks::walk::{Said, accounted, chain_pages, pages_under, walk};
use hardwood_format::PageNumber;
use hardwood_format::hash::Blake3;
use hardwood_format::journal::{Op, Record};
use hardwood_format::leaf::{Limits, Spill};
use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{Error, Hold};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::tree::{self, At};
use hardwood_sim::machine::{Machine, Name, Process};

const WHICH: [u8; 16] = *b"no record holds.";
const TREE: &[u8] = b"t";
const PAGES: [u32; 5] = [4096, 8192, 16_384, 32_768, 65_536];

fn get(hold: &mut Hold<Process>, key: &[u8]) -> Option<Vec<u8>> {
    hold.catch_up().expect("it follows");
    match hold.tree().get(At::Newest, TREE, key) {
        Err(tree::Error::NoSuchTree) => None,
        got => got.expect("it is read"),
    }
}

/// Every page before the end is the newest commit's, free, or waiting.
fn somebodys(machine: &Machine, hold: &mut Hold<Process>, page: u32, at: &str) {
    hold.catch_up().expect("it follows");
    let file = machine.bytes(Name::Data).expect("there is data");
    let lock = hold.lock_file();
    let words = lock.words(lock.state().in_use);
    let newest = walk(&file, words.catalog).unwrap_or_else(|failed| panic!("{at}: {failed}"));
    let db = hold.tree();
    let space = words
        .space
        .map(|spill| chain_pages(&file, spill, u64::from(page)).unwrap_or_else(|failed| panic!("{at}: {failed}")));
    let mut said = Said {
        end: db.store().end(),
        free: db.space().free_and_out(),
        waiting: BTreeSet::new(),
        space: space.unwrap_or_default(),
    };
    for (_, (first, pages)) in db.space().queued() {
        said.waiting.extend(first..first + pages);
    }
    for (_, child, level) in db.dropped().collect::<Vec<_>>() {
        said.waiting.extend(pages_under(&file, &child, level).unwrap_or_else(|failed| panic!("{at}: {failed}")));
    }
    accounted(&newest, &[], &said).unwrap_or_else(|failed| panic!("{at}: {failed}"));
}

/// Every row committed reads as the reference says, and `absent` reads as nothing.
fn as_said(hold: &mut Hold<Process>, rows: &BTreeMap<Vec<u8>, Vec<u8>>, absent: &[Vec<u8>], at: &str) {
    for (key, value) in rows {
        assert!(get(hold, key).as_ref() == Some(value), "{at}: a row committed reads otherwise");
    }
    for key in absent {
        assert!(get(hold, key).is_none(), "{at}: a key of the refused write is there");
    }
    hold.tree().verify(Seq::NONE).unwrap_or_else(|failed| panic!("{at}: {failed:?}"));
}

/// What the write's last operation is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Last {
    /// A value a cell holds, beside a key that with it no record holds: refused.
    Short,
    /// A key no record holds, with a value a cell holds or one longer: refused.
    KeyAlone { long: bool },
    /// A value a byte or more longer than a cell holds, beside a key no record holds with it: linked.
    Linked,
}

#[test]
// holds: commit.what-no-record-holds-is-refused
fn a_write_with_an_operation_no_record_holds_is_refused_whole_and_the_next_commits() {
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for seed in 0..96 {
        let mut drawn = Drawn::new(seed);
        let page = PAGES[drawn.below(PAGES.len() as u64) as usize];
        let cell = Limits::of(page as usize).value;
        let machine = Machine::new();
        let mut hold = Hold::make(machine.process(), page, WHICH, LEAST, 1).expect("it is made");
        let mut rows: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
        for n in 0..1 + drawn.below(6) {
            let (key, value) = (format!("before {n}").into_bytes(), vec![n as u8; 1 + drawn.below(200) as usize]);
            hold.transact(|db| db.put(TREE, &key, &value).map(|_| ())).expect("it is committed");
            rows.insert(key, value);
        }
        let last = match drawn.below(4) {
            0 | 1 => Last::Short,
            2 => Last::KeyAlone { long: drawn.once_in(2) },
            _ => Last::Linked,
        };
        let value_len = match last {
            // Every length a cell holds, its last byte more often than the others.
            Last::Short | Last::KeyAlone { long: false } => {
                if drawn.once_in(4) {
                    cell
                } else {
                    drawn.below(cell as u64 + 1) as usize
                }
            }
            Last::KeyAlone { long: true } => Record::OPS + 1 + drawn.below(4096) as usize,
            Last::Linked => cell + 1 + if drawn.once_in(2) { 0 } else { drawn.below(64) as usize },
        };
        let value: Vec<u8> = (0..value_len).map(|i| (i as u64 ^ seed) as u8).collect();
        let over = 1 + if drawn.once_in(2) { 0 } else { drawn.below(5_000) as usize };
        // A key so long that a record holds no put of it beside this value, but for `over`.
        let put_over = || Record::OPS - Op::Put { tree: TREE, key: &[], value: &value }.bytes();
        let key_len = match last {
            Last::KeyAlone { .. } => Record::OPS + over,
            Last::Short => put_over() + over,
            // As long as the link of it still fits a record, and no longer: a record holds a link of it where it does
            // not hold the put.
            Last::Linked => {
                let spill = Spill {
                    len: value_len as u64,
                    page: PageNumber::new(1).expect("not page 0"),
                    hash: Blake3::of(&value),
                    head: false,
                };
                let link_over = Record::OPS - Op::Link { tree: TREE, key: &[], value: spill }.bytes();
                put_over() + 1 + (over - 1) % (link_over - put_over())
            }
        };
        let long_key: Vec<u8> = (0..key_len).map(|i| (i as u64).wrapping_mul(seed | 1) as u8).collect();
        assert!(Op::Put { tree: TREE, key: &long_key, value: &value }.bytes() > Record::OPS, "seed {seed}: reached");
        // Before it in the same write: puts, a delete, and now and then a value no record holds, linked from pages of
        // the write's own.
        let mut before: Vec<(Vec<u8>, Option<Vec<u8>>)> = Vec::new();
        for n in 0..drawn.below(4) {
            before.push((format!("refused {n}").into_bytes(), Some(vec![0xEE; 1 + drawn.below(300) as usize])));
        }
        if drawn.once_in(3) {
            before.push((b"refused long".to_vec(), Some(vec![0xDD; Record::OPS + 1 + drawn.below(9_000) as usize])));
        }
        if let Some(key) = rows.keys().next().cloned()
            && drawn.once_in(2)
        {
            before.push((key, None));
        }
        let at =
            format!("seed {seed}, page {page}, {last:?}, value {value_len}, key {key_len}, {} before", before.len());
        let answered = hold.transact(|db| {
            for (key, value) in &before {
                match value {
                    Some(value) => drop(db.put(TREE, key, value)?),
                    None => drop(db.delete(TREE, key)?),
                }
            }
            db.put(TREE, &long_key, &value).map(|_| ())
        });
        let refused: Vec<Vec<u8>> = before
            .iter()
            .filter(|(_, value)| value.is_some())
            .map(|(key, _)| key.clone())
            .chain([long_key.clone()])
            .collect();
        match last {
            Last::Short | Last::KeyAlone { .. } => {
                assert!(matches!(answered, Err(Error::TooLarge)), "{at}: {answered:?}");
                as_said(&mut hold, &rows, &refused, &at);
            }
            Last::Linked => {
                answered.unwrap_or_else(|failed| panic!("{at}: {failed:?}"));
                for (key, value) in &before {
                    match value {
                        Some(value) => drop(rows.insert(key.clone(), value.clone())),
                        None => drop(rows.remove(key)),
                    }
                }
                rows.insert(long_key.clone(), value.clone());
                as_said(&mut hold, &rows, &[], &at);
            }
        }
        somebodys(&machine, &mut hold, page, &at);
        // The next write commits as ever.
        let (key, after) = (b"after".to_vec(), vec![0xAF; 1 + drawn.below(cell as u64) as usize]);
        hold.transact(|db| db.put(TREE, &key, &after).map(|_| ())).unwrap_or_else(|failed| panic!("{at}: {failed:?}"));
        rows.insert(key, after);
        let absent = if last == Last::Linked { Vec::new() } else { refused };
        as_said(&mut hold, &rows, &absent, &format!("{at}, after"));
        somebodys(&machine, &mut hold, page, &format!("{at}, after"));
        // And after a restart, from the journal: nothing of the refused write was written to be replayed.
        hold.sync().unwrap_or_else(|failed| panic!("{at}: {failed:?}"));
        drop(hold);
        machine.restart(seed);
        let mut opened = Hold::open(machine.process(), WHICH, LEAST).expect("it opens");
        as_said(&mut opened, &rows, &absent, &format!("{at}, restarted"));
        somebodys(&machine, &mut opened, page, &format!("{at}, restarted"));
        *seen.entry(format!("{last:?}")).or_default() += 1;
        *seen.entry(format!("page {page}")).or_default() += 1;
        if value_len == cell {
            *seen.entry("a value of all a cell holds".to_owned()).or_default() += 1;
        }
        if value_len == cell + 1 {
            *seen.entry("a value a byte longer".to_owned()).or_default() += 1;
        }
        if before.iter().any(|(key, _)| key == b"refused long") && last != Last::Linked {
            *seen.entry("a linked value refused with it".to_owned()).or_default() += 1;
        }
    }
    eprintln!("too large: {seen:?}");
    for (what, least) in [
        ("Short", 20),
        ("KeyAlone { long: false }", 5),
        ("KeyAlone { long: true }", 5),
        ("Linked", 10),
        ("a value of all a cell holds", 5),
        ("a value a byte longer", 3),
        ("a linked value refused with it", 5),
    ] {
        assert!(seen.get(what).copied().unwrap_or(0) >= least, "{what}: {seen:?}");
    }
    for page in PAGES {
        assert!(seen.get(&format!("page {page}")).copied().unwrap_or(0) >= 8, "page {page}: {seen:?}");
    }
}
