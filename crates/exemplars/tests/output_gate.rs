//! apack-state's output gate on the door: what a step says, and what a read lets out, is held until the commit it
//! came from is durable, and released by `durable(seq)`. The database is opened with no mode: whether a caller
//! waits for durability is the caller's, call by call, and one that never asks costs the others nothing.

#![cfg(unix)]

use std::collections::VecDeque;

use hardwood::{Db, Durability, Seq};
use hardwood_exemplars::Place;

/// What has been said and not yet let out, each line with the commit it depends on, in the order said.
#[derive(Default)]
struct Gate {
    held: VecDeque<(Seq, String)>,
}

impl Gate {
    /// Hold `line` until the commit of `seq` is durable.
    fn hold(&mut self, seq: Seq, line: &str) {
        self.held.push_back((seq, line.to_owned()));
    }

    /// Let out every line whose commit is durable, in order, and drop any whose commit is lost: durable commits
    /// are a prefix, so the first not yet durable holds back the rest.
    fn release(&mut self, db: &Db) -> Vec<String> {
        let mut out = Vec::new();
        while let Some((seq, _)) = self.held.front() {
            match db.durable(*seq).expect("it answers") {
                Durability::Durable => out.push(self.held.pop_front().expect("it is there").1),
                Durability::Lost => drop(self.held.pop_front()),
                Durability::NotYet => break,
            }
        }
        out
    }
}

fn step(db: &Db, key: &[u8]) -> Seq {
    let (_, commit) = db.write(|tx| tx.put(b"events", key, b"seen")).expect("it commits");
    commit.seq
}

// holds: use.output-gate
#[test]
fn what_a_step_says_is_held_until_its_commit_is_durable_and_released_by_it() {
    let place = Place::new("gate");
    // No mode is chosen at open: there is none to choose.
    let db = Db::open(place.path()).expect("it opens");
    let mut gate = Gate::default();

    let first = step(&db, b"a");
    gate.hold(first, "a is seen");
    let second = step(&db, b"b");
    gate.hold(second, "b is seen");
    assert_eq!(gate.release(&db), Vec::<String>::new(), "nothing is let out before its commit is durable");

    // A read lets out what it read under the number of the commit it read.
    let (count, read_at) = db.read(|snap| snap.count(b"events")).expect("it reads");
    assert_eq!(read_at, second);
    gate.hold(read_at, &format!("{count} events"));
    assert!(gate.release(&db).is_empty());

    // A caller that never asks for durability writes as any other does, and waits for nothing.
    let third = step(&db, b"c");
    assert_eq!(db.durable(third).expect("it answers"), Durability::NotYet);

    // Durability asked of the second commit is had for every commit up to it, and the gate lets out in order.
    assert_eq!(db.wait_durable(second).expect("it syncs"), Durability::Durable);
    assert_eq!(gate.release(&db), vec!["a is seen", "b is seen", "2 events"]);
    assert!(gate.held.is_empty());

    // A line held on a commit not yet durable stays held while others are let out.
    let fourth = step(&db, b"d");
    gate.hold(fourth, "d is seen");
    assert!(gate.release(&db).is_empty());
    assert_eq!(db.wait_durable(fourth).expect("it syncs"), Durability::Durable);
    assert_eq!(db.durable(third).expect("it answers"), Durability::Durable, "a prefix: the third came with it");
    assert_eq!(gate.release(&db), vec!["d is seen"]);
}
