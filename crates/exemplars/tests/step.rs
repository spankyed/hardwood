//! An apack-state step on the door: the step is one write, each handler a unit inside it, and each repository
//! command a unit inside its handler. A command that is refused is undone and its handler goes on; a handler that
//! fails is undone whole and the step goes on; a step that fails commits nothing. What the step's handlers changed
//! and what it said are in one commit, read whole or not at all.

#![cfg(unix)]

use std::ops::Bound;

use hardwood::{Commit, Db, Error, Row, Seq, Tx};
use hardwood_exemplars::Place;

/// Why a repository command or a handler did not do what it was asked: the consumer's own error.
#[derive(Debug, PartialEq)]
enum Refused {
    /// The row a command was to make is there already.
    Taken,
    /// There is none of what was to be taken.
    NoneLeft,
    /// The handler gave up, after what its commands did.
    GaveUp,
    /// The door refused.
    Door(Error),
}

impl From<Error> for Refused {
    fn from(error: Error) -> Refused {
        Refused::Door(error)
    }
}

/// The repository: commands over tables, each a unit of its own, so that one refused is undone and the handler
/// that asked goes on.
mod repository {
    use super::{Refused, Tx};

    /// Make the row `key` of `table`, refused if it is there: what a unique index does.
    pub fn insert(tx: &mut Tx<'_>, table: &[u8], key: &[u8], value: &[u8]) -> Result<(), Refused> {
        tx.unit(|tx| {
            if tx.get(table, key)?.is_some() {
                return Err(Refused::Taken);
            }
            tx.put(table, key, value)?;
            Ok(())
        })
    }

    /// Take one of `item` from stock, refused if there is none: the count is written down to zero first and the
    /// refusal comes after, so the unit has something to undo.
    pub fn take(tx: &mut Tx<'_>, item: &[u8]) -> Result<u64, Refused> {
        tx.unit(|tx| {
            let had = tx.get(b"stock", item)?.map_or(0, |bytes| u64::from_le_bytes(bytes.try_into().expect("a count")));
            let left = had.saturating_sub(1);
            tx.put(b"stock", item, &left.to_le_bytes())?;
            if had == 0 {
                return Err(Refused::NoneLeft);
            }
            Ok(left)
        })
    }
}

/// An event a step handles: an order of `item` under the number `order`.
struct Order<'a> {
    order: &'a [u8],
    item: &'a [u8],
}

/// What a handler said: a line for the step's output.
type Said = Vec<u8>;

/// A handler of a step, by name.
type Handler = (&'static str, fn(&mut Tx<'_>, &Order<'_>) -> Result<Said, Refused>);

/// The handlers, in the order a step runs them. Each is a unit: a handler that fails is undone whole.
fn handlers() -> Vec<Handler> {
    vec![
        // Places the order, and takes the item from stock if there is one: an order is kept either way.
        ("orders", |tx, order| {
            repository::insert(tx, b"orders", order.order, order.item)?;
            match repository::take(tx, order.item) {
                Ok(left) => Ok(format!("placed; {left} left").into_bytes()),
                Err(Refused::NoneLeft) => {
                    repository::insert(tx, b"backorders", order.order, order.item)?;
                    Ok(b"placed; backordered".to_vec())
                }
                Err(other) => Err(other),
            }
        }),
        // Bills the order, and gives up on an item it has no price for, after it wrote the bill.
        ("billing", |tx, order| {
            repository::insert(tx, b"bills", order.order, b"open")?;
            if order.item == b"unpriced" {
                return Err(Refused::GaveUp);
            }
            Ok(b"billed".to_vec())
        }),
    ]
}

/// One step: the event noted, each handler run as a unit, and what each said kept beside what it did, all in one
/// commit. A handler that fails says so, and its work is undone. An event already handled fails the step whole.
fn step(db: &Db, n: u64, order: &Order<'_>) -> Result<Commit, Refused> {
    let ((), commit) = db.write(|tx| {
        repository::insert(tx, b"steps", &n.to_be_bytes(), order.order)?;
        for (at, (name, handler)) in handlers().into_iter().enumerate() {
            let said = match tx.unit(|tx| handler(tx, order)) {
                Ok(said) => said,
                Err(Refused::Door(error)) => return Err(Refused::Door(error)),
                Err(refused) => format!("{name} failed: {refused:?}").into_bytes(),
            };
            let key = [n.to_be_bytes().as_slice(), &[at as u8]].concat();
            tx.put(b"said", &key, &said)?;
        }
        Ok(())
    })?;
    Ok(commit)
}

/// Every row of `table`, and the commit they were read at.
fn rows(db: &Db, table: &[u8]) -> (Vec<Row>, Seq) {
    db.read(|snap| snap.scan(table, &(Bound::Unbounded, Bound::Unbounded), false, usize::MAX)).expect("it reads")
}

fn has(db: &Db, table: &[u8], key: &[u8]) -> bool {
    rows(db, table).0.iter().any(|(at, _)| at == key)
}

// holds: use.step
#[test]
fn a_step_of_handlers_and_commands_is_one_write_and_each_failure_is_undone_at_its_own_level() {
    let place = Place::new("step");
    let db = Db::open(place.path()).expect("it opens");
    db.write(|tx| tx.put(b"stock", b"lamp", &1_u64.to_le_bytes()).map(|_| ())).expect("stocked");

    // Each step is one commit, the next after the one before.
    let mut before = db.committed();
    let mut step_at = |n: u64, order: &Order<'_>| {
        let made = step(&db, n, order);
        if let Ok(commit) = made {
            assert_eq!(before.next(), Some(commit.seq), "step {n} is the one commit after the one before");
            assert_eq!(db.committed(), commit.seq);
            before = commit.seq;
        }
        made
    };

    // Every handler succeeds.
    step_at(1, &Order { order: b"o1", item: b"lamp" }).expect("step 1");
    // The stock is gone: the command that takes it is refused and undone, its count written to zero and then put
    // back, and its handler goes on to a backorder.
    step_at(2, &Order { order: b"o2", item: b"lamp" }).expect("step 2");
    // Billing gives up on an unpriced item after writing a bill: the bill is undone, and the order is kept.
    step_at(3, &Order { order: b"o3", item: b"unpriced" }).expect("step 3");
    step_at(4, &Order { order: b"o4", item: b"lamp" }).expect("step 4");
    // Step 4 again, as an event delivered twice: its first command is refused, the step fails whole, and nothing
    // of it is committed, though its handlers would have placed and billed the order.
    let committed = db.committed();
    let again = step(&db, 4, &Order { order: b"o5", item: b"lamp" });
    assert_eq!(again.err(), Some(Refused::Taken), "a step already taken is refused whole");
    assert_eq!(db.committed(), committed, "and commits nothing");

    assert!(has(&db, b"orders", b"o1") && has(&db, b"orders", b"o2") && has(&db, b"orders", b"o3"));
    assert!(!has(&db, b"orders", b"o5"), "the step that failed placed nothing");
    assert!(has(&db, b"backorders", b"o2"), "the handler went on after its refused command");
    assert!(!has(&db, b"backorders", b"o1"));
    let stock = rows(&db, b"stock").0;
    assert_eq!(stock, vec![(b"lamp".to_vec(), 0_u64.to_le_bytes().to_vec())], "the refused take left stock as it was");
    assert!(has(&db, b"bills", b"o1") && has(&db, b"bills", b"o2"));
    assert!(!has(&db, b"bills", b"o3"), "the handler that gave up is undone whole");

    // What the step said is in the commit that holds what it did: read at one snapshot, both or neither.
    let ((said, orders), seq) = db
        .read(|snap| {
            let all = (Bound::Unbounded, Bound::Unbounded);
            Ok::<_, Error>((snap.scan(b"said", &all, false, usize::MAX)?, snap.count(b"orders")?))
        })
        .expect("it reads");
    assert_eq!(seq, db.committed());
    assert_eq!(said.len() as u64, 2 * orders, "two handlers said something for each order placed");
    let line = |n: u64, at: u8| {
        let key = [n.to_be_bytes().as_slice(), &[at]].concat();
        said.iter().find(|(k, _)| *k == key).map(|(_, v)| String::from_utf8(v.clone()).expect("text"))
    };
    assert_eq!(line(2, 0).as_deref(), Some("placed; backordered"));
    assert_eq!(line(3, 1).as_deref(), Some("billing failed: GaveUp"));
}

/// apack-state nests three deep on every step; the door's units nest as deep as the caller nests them, each undone
/// on its own error and kept on its own success.
// holds: use.step
#[test]
fn units_nest_as_deep_as_the_caller_nests_them() {
    let place = Place::new("deep");
    let db = Db::open(place.path()).expect("it opens");
    fn nest(tx: &mut Tx<'_>, depth: u8) -> Result<(), Refused> {
        tx.put(b"deep", &[depth], b"kept")?;
        if depth == 0 {
            return Ok(());
        }
        // An odd depth's inner unit fails after it nested further: all it did is undone, and this level goes on.
        let inner = tx.unit(|tx| {
            nest(tx, depth - 1)?;
            if depth % 2 == 1 { Err(Refused::GaveUp) } else { Ok(()) }
        });
        assert_eq!(inner.is_err(), depth % 2 == 1);
        Ok(())
    }
    let (_, commit) = db.write(|tx| nest(tx, 12)).expect("it commits");
    let (kept, seq) = rows(&db, b"deep");
    assert_eq!(seq, commit.seq);
    // Depth 12 is kept; its unit (11 and under) is even at 12, so kept; 11's unit fails, so 10 and under are gone.
    let depths: Vec<u8> = kept.iter().map(|(key, _)| key[0]).collect();
    assert_eq!(depths, vec![11, 12]);
}
