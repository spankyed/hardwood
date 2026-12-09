//! Values filled under a lease and linked to keys, and what a write does with them before its commit: deleted, put over,
//! linked under two keys, gone back to a savepoint from before. Every page before the end is the newest commit's, free,
//! or waiting, whatever was linked and then let go of in the write that linked it.

use std::collections::BTreeSet;

use hardwood_checks::walk::{Said, accounted, chain_pages, pages_under, walk};
use hardwood_kernel::commit::{Error, Hold, Lease};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::tree::{At, Db};
use hardwood_sim::machine::{Machine, Name, Process};

const WHICH: [u8; 16] = *b"linked, let go. ";
const PAGE: u64 = 4096;

fn somebodys(machine: &Machine, hold: &mut Hold<Process>, at: &str) {
    hold.catch_up().expect("it follows");
    let file = machine.bytes(Name::Data).expect("there is data");
    let lock = hold.lock_file();
    let words = lock.words(lock.state().in_use);
    let newest = walk(&file, words.catalog).unwrap_or_else(|failed| panic!("{at}: {failed}"));
    let db = hold.tree();
    let space =
        words.space.map(|spill| chain_pages(&file, spill, PAGE).unwrap_or_else(|failed| panic!("{at}: {failed}")));
    let space = space.unwrap_or_default();
    let mut said = Said { end: db.store().end(), free: db.space().free_and_out(), waiting: BTreeSet::new(), space };
    for (_, (first, pages)) in db.space().queued() {
        said.waiting.extend(first..first + pages);
    }
    for (_, child, level) in db.dropped().collect::<Vec<_>>() {
        said.waiting.extend(pages_under(&file, &child, level).unwrap_or_else(|failed| panic!("{at}: {failed}")));
    }
    accounted(&newest, &[], &said).unwrap_or_else(|failed| panic!("{at}: {failed}"));
}

fn filled(hold: &mut Hold<Process>, pages: u64, byte: u8) -> (Lease, hardwood_format::leaf::Spill) {
    let lease = hold.lease(pages).expect("it is leased");
    let len = pages * PAGE - 100;
    hold.fill(&lease, 0, &vec![byte; usize::try_from(len).expect("it fits")]).expect("it is filled");
    let value = hold.sealed(&lease, len).expect("it is sealed");
    (lease, value)
}

/// What a write does with a value it linked, before its commit.
#[derive(Clone, Copy, Debug)]
enum Then {
    Kept,
    Deleted,
    PutOver,
    DroppedTree,
    LinkedAgain,
    BackToBefore,
}

#[test]
fn a_value_linked_and_let_go_of_in_the_same_write_is_somebodys() {
    for then in [Then::Kept, Then::Deleted, Then::PutOver, Then::DroppedTree, Then::LinkedAgain, Then::BackToBefore] {
        for commits_after in [0, 3] {
            let at = format!("{then:?}, {commits_after} commits after");
            let machine = Machine::new();
            let mut hold = Hold::make(machine.process(), 4096, WHICH, LEAST, 1).expect("it is made");
            hold.transact(|db| db.put(b"t", b"before", &[1; 40])).expect("it is committed");
            let (_first, one) = filled(&mut hold, 3, 0xA1);
            let (_second, two) = filled(&mut hold, 2, 0xB2);
            let answered = hold.transact(|db: &mut Db<_>| {
                let mark = db.savepoint()?;
                db.link(b"t", b"k", one)?;
                match then {
                    Then::Kept => {}
                    Then::Deleted => drop(db.delete(b"t", b"k")?),
                    Then::PutOver => drop(db.put(b"t", b"k", b"small")?),
                    Then::DroppedTree => drop(db.drop_tree(b"t")?),
                    Then::LinkedAgain => drop(db.link(b"t", b"k", two)?),
                    Then::BackToBefore => db.rollback(mark)?,
                }
                Ok(())
            });
            match answered {
                Ok(_) | Err(Error::NotLeased) => {}
                Err(failed) => panic!("{at}: {failed:?}"),
            }
            somebodys(&machine, &mut hold, &at);
            for n in 0..commits_after {
                hold.transact(|db| db.put(b"u", &[n], &[n; 3000])).expect("it is committed");
                somebodys(&machine, &mut hold, &format!("{at}, after {n}"));
            }
            let found = hold.tree().get(At::Newest, b"t", b"k").ok().flatten();
            match then {
                Then::Kept => assert_eq!(found.map(|value| value.len()), Some(3 * 4096 - 100), "{at}"),
                Then::LinkedAgain => assert_eq!(found.map(|value| value.len()), Some(2 * 4096 - 100), "{at}"),
                Then::PutOver => assert_eq!(found.as_deref(), Some(&b"small"[..]), "{at}"),
                _ => assert_eq!(found, None, "{at}"),
            }
        }
    }
}
