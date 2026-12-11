//! What a commit reads of a subtree dropped whole, and frees, it does not write over: it waits under that commit,
//! and is free as the next commit begins. A commit refused leaves what was dropped as it found it, to be read again, so a page of it the refused
//! commit had written over would be read as damage by the next.
//!
//! Found by the checks' long runs under refusals (`crates/checks/tests/kernel.rs`, deep drawing, one call in 25, seed
//! 1, on #354's head): a commit walked a dropped page, freed it at once since nothing held the commit that dropped
//! it, took it for a page of its space chain, wrote it, and was refused at a later call. The commit again read the
//! page as the dropped one, and its store was poisoned.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::rc::Rc;

use hardwood_kernel::system::{Fault, File};
use hardwood_kernel::tree::{At, Db};
use hardwood_sim::Sim;

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u64 = 4096;

/// A file in memory that refuses one write of a check's choosing, before it is made or once it is, as a system that
/// wrote and then failed answers; and logs the pages written.
struct Refuses {
    sim: Sim,
    /// How many writes are made before the one refused, if one is to be, and whether it is refused once it is made.
    left: Refusal,
    /// The pages each write made covered, a call at a time.
    written: Rc<RefCell<Vec<Vec<u64>>>>,
}

impl File for Refuses {
    fn len(&self) -> u64 {
        self.sim.len()
    }
    fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
        self.sim.copy_out(at, into)
    }
    fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
        let after = match self.left.get() {
            Some((0, false)) => {
                self.left.set(None);
                return Err(Fault::Io(5));
            }
            Some((0, true)) => {
                self.left.set(None);
                true
            }
            Some((n, after)) => {
                self.left.set(Some((n - 1, after)));
                false
            }
            None => false,
        };
        self.written.borrow_mut().push((at / PAGE..(at + bytes.len() as u64).div_ceil(PAGE)).collect());
        self.sim.write(at, bytes)?;
        if after { Err(Fault::Io(5)) } else { Ok(()) }
    }
    fn grow(&mut self, len: u64) -> Result<(), Fault> {
        self.sim.grow(len)
    }
    fn punch(&mut self, at: u64, len: u64) -> Result<(), Fault> {
        self.sim.punch(at, len)
    }
    fn cut(&mut self, len: u64) -> Result<(), Fault> {
        self.sim.cut(len)
    }
    fn sync(&mut self) -> Result<(), Fault> {
        self.sim.sync()
    }
}

/// A database whose last commit dropped a tree of twenty thousand rows whole, more pages than a commit walks: so the
/// next commit walks pages of it that nothing holds. Beside it is another as large, which each commit after takes rows
/// from here and there, so that what is free is in pieces, and a page the space chain takes is not always the one past
/// the commit's run. With the file's refusal and its log.
/// How many writes are made before the one refused, if one is to be, and whether it is refused once it is made.
type Refusal = Rc<Cell<Option<(u64, bool)>>>;
type Written = Rc<RefCell<Vec<Vec<u64>>>>;

fn dropped() -> (Db<Refuses>, Refusal, Written) {
    let (left, written) = (Rc::new(Cell::new(None)), Rc::new(RefCell::new(Vec::new())));
    let file = Refuses { sim: Sim::new(), left: Rc::clone(&left), written: Rc::clone(&written) };
    let mut db = Db::create(file, PAGE as u32, WHICH).expect("an empty file takes a database");
    for chunk in 0..4u64 {
        db.begin().expect("no write is open");
        for n in chunk * 5_000..(chunk + 1) * 5_000 {
            db.put(b"t", format!("row/{n:08}").as_bytes(), &[n as u8; 100]).expect("a write is open");
            db.put(b"v", format!("row/{n:08}").as_bytes(), &[n as u8; 100]).expect("a write is open");
        }
        db.commit().expect("it is committed");
    }
    db.begin().expect("no write is open");
    assert!(db.drop_tree(b"t").expect("a write is open"), "the tree was there");
    db.commit().expect("it is committed");
    assert!(db.dropped().next().is_some(), "more was dropped than one commit walks");
    (db, left, written)
}

/// Commit one row, taking forty rows here and there from the tree beside the one dropped: the calls the commit made
/// to write, each the pages it covered.
fn one_row(
    db: &mut Db<Refuses>,
    written: &RefCell<Vec<Vec<u64>>>,
    n: u64,
) -> Result<Vec<Vec<u64>>, hardwood_kernel::tree::Error> {
    db.begin().expect("no write is open");
    db.put(b"u", format!("one/{n:04}").as_bytes(), b"a row").expect("a write is open");
    for k in 0..40u64 {
        _ = db.delete(b"v", format!("row/{:08}", (n * 7_919 + k * 499) % 20_000).as_bytes()).expect("a write is open");
    }
    written.borrow_mut().clear();
    let made = db.commit();
    let calls = written.borrow().clone();
    made.map(|_| calls)
}

/// The figure written before it was read: a commit that walks what was dropped writes no page that was not free,
/// waiting, or past the end of the file as it began, at every commit until all that was dropped is read. What waits
/// and nothing holds it frees as it begins; what it walks of what was dropped waits under it, as what it stopped
/// using does, so that with nothing held all that waits after a commit waits under it.
#[test]
fn a_commit_writes_no_page_it_walked_and_freed() {
    let (mut db, _, written) = dropped();
    let mut walked = 0;
    for n in 0.. {
        if db.dropped().next().is_none() {
            break;
        }
        let space = db.space();
        let may: BTreeSet<u64> = space
            .free()
            .chain(space.queued().map(|(_, extent)| extent))
            .flat_map(|(first, pages)| first..first + pages)
            .collect();
        let end = db.store().end();
        let calls = one_row(&mut db, &written, n).expect("it is committed");
        let over: Vec<u64> =
            calls.iter().flatten().filter(|page| **page < end && !may.contains(page)).copied().collect();
        assert_eq!(over, Vec::<u64>::new(), "commit {n} wrote pages that were not free or waiting as it began");
        // Nothing is held: what waits is what the newest commit stopped using or walked, for the next to free.
        let newest = u64::from_le_bytes(db.seq(At::Newest).expect("it is there").to_bytes());
        let older: Vec<_> = db.space().queued().filter(|(commit, _)| *commit != newest).collect();
        assert_eq!(older, [], "commit {n}: what waits under a commit nothing holds but the newest");
        walked += 1;
    }
    assert!(walked >= 2, "what was dropped was walked over {walked} commits");
}

/// Each commit after the drop refused at each of its calls to write in turn, before the call is made and once it is,
/// and then made with what the store kept let go: it reads what was dropped from the file as it was, and so does every
/// commit after, to the last of it.
#[test]
fn a_commit_refused_after_it_walked_what_was_dropped_leaves_it_to_be_read_again() {
    // The calls each commit after the drop makes to write, made as they are with nothing refused.
    let calls: Vec<usize> = {
        let (mut db, _, written) = dropped();
        let mut calls = Vec::new();
        for n in 0.. {
            if db.dropped().next().is_none() {
                break;
            }
            calls.push(one_row(&mut db, &written, n).expect("it is committed").len());
        }
        calls
    };
    let mut refused = 0;
    for (which, &made) in calls.iter().enumerate() {
        for (at, after) in (0..made as u64).flat_map(|at| [(at, false), (at, true)]) {
            let (mut db, left, written) = dropped();
            for n in 0..which as u64 {
                one_row(&mut db, &written, n).expect("it is committed");
            }
            left.set(Some((at, after)));
            let first = one_row(&mut db, &written, which as u64);
            left.set(None);
            if first.is_err() {
                refused += 1;
                // What the store kept of the pages the refused commit read is let go, as a store that keeps a few
                // hundred pages lets go of them over a long run: the commit again reads what was dropped from the file.
                db.forget();
                db.commit().unwrap_or_else(|error| {
                    panic!("commit {which} refused at write {at} (after: {after}), then: {error:?}")
                });
            }
            let mut n = which as u64 + 1;
            while db.dropped().next().is_some() {
                one_row(&mut db, &written, n).unwrap_or_else(|error| {
                    panic!("commit {which} refused at write {at} (after: {after}); commit {n}: {error:?}")
                });
                n += 1;
            }
            assert_eq!(
                db.put_off(),
                0,
                "commit {which} refused at write {at} (after: {after}): a dropped page could not be read"
            );
        }
    }
    assert!(refused > 0, "no write was refused");
}
