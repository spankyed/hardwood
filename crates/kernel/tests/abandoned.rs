//! A commit stopped by a panic before or after any call it makes, the write then abandoned: the space is had again from what the
//! newest commit says, the next commit is made on it, and what that one says of the space is what one that read it
//! fresh has.
//!
//! The next commit is numbered as the stopped one was, as a hold numbers it from the lock file's words. Stopped after
//! it wrote a page of its chain, the file has a chain page stamped with that number which no commit names. The next
//! commit's chain is read back past it: a chain is read from what names it, and a follow stops only at the page that
//! is the one it has, by page, checksum and stamp together, never at another of the same stamp. The stops after the
//! stopped commit wrote a chain page are what reach that, and the test counts them. A commit writes its chain's pages
//! in the call that writes its runs (W3b), the last it makes when the chain lies past them, so a stop after a call
//! is what reaches it there: a panic once the file has the pages, before anything names the commit.

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};

use hardwood_format::branch::Child;
use hardwood_format::seq::Seq;
use hardwood_format::space;
use hardwood_kernel::system::{Fault, File};
use hardwood_kernel::tree::{At, Db};
use hardwood_sim::Sim;

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u32 = 4096;
/// A file that is stopped at no call.
const NEVER: u64 = u64::MAX;

/// A file in memory that panics at a call of a check's choosing, as a bug of the kernel's own would there.
struct Stops {
    sim: Sim,
    /// How many calls are made before the one that panics.
    left: Cell<u64>,
    /// Whether that one panics once it is made, and not before.
    after: Cell<bool>,
}

impl Stops {
    fn new(sim: Sim) -> Stops {
        Stops { sim, left: Cell::new(NEVER), after: Cell::new(false) }
    }

    /// A call, stopped before it is made or once it is.
    fn call<T>(&self, made: impl FnOnce() -> T) -> T {
        call((&self.left, &self.after), made)
    }
}

impl File for Stops {
    fn len(&self) -> u64 {
        self.sim.len()
    }

    fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
        self.call(|| self.sim.copy_out(at, into))
    }

    fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
        let sim = &mut self.sim;
        let left = (&self.left, &self.after);
        call(left, || sim.write(at, bytes))
    }

    fn grow(&mut self, len: u64) -> Result<(), Fault> {
        let sim = &mut self.sim;
        let left = (&self.left, &self.after);
        call(left, || sim.grow(len))
    }

    fn punch(&mut self, at: u64, len: u64) -> Result<(), Fault> {
        let sim = &mut self.sim;
        let left = (&self.left, &self.after);
        call(left, || sim.punch(at, len))
    }

    fn cut(&mut self, len: u64) -> Result<(), Fault> {
        let sim = &mut self.sim;
        let left = (&self.left, &self.after);
        call(left, || sim.cut(len))
    }

    fn sync(&mut self) -> Result<(), Fault> {
        let sim = &mut self.sim;
        let left = (&self.left, &self.after);
        call(left, || sim.sync())
    }
}

/// A call, stopped before it is made or once it is: by the counts alone, for a file borrowed to be changed.
fn call<T>((left, after): (&Cell<u64>, &Cell<bool>), made: impl FnOnce() -> T) -> T {
    let stops = |left: &Cell<u64>| match left.get() {
        NEVER => {}
        0 => {
            left.set(NEVER);
            panic!("stopped at a call");
        }
        n => left.set(n - 1),
    };
    if !after.get() {
        stops(left);
    }
    let made = made();
    if after.get() {
        stops(left);
    }
    made
}

/// Everything a commit says of the space: the end, the free extents, what waits, and what was dropped and not yet
/// read.
type Said = (u64, Vec<(u64, u64)>, Vec<(u64, (u64, u64))>, Vec<(u64, Child, u8)>);

/// What the newest commit says of the space, as the writer has it: what is leased is free by what a commit says.
fn writers(db: &Db<Stops>) -> Said {
    let mut waiting: Vec<_> = db.space().queued().collect();
    waiting.sort_unstable();
    (db.store().end(), db.space().free_and_out(), waiting, db.dropped().collect())
}

/// What one that has nothing of the space comes to of what the newest commit of `db` says.
fn fresh(db: &Db<Stops>) -> Said {
    let mut sim = Sim::new();
    sim.grow(db.store().file().sim.len()).expect("it grows");
    sim.write(0, db.store().file().sim.bytes()).expect("it is written");
    let mut read = Db::open(sim).expect("it opens");
    let space = db.space_of(At::Newest).expect("it is there").expect("a commit says what the space is");
    read.adopt_space(space).expect("it is what the commit wrote");
    let mut waiting: Vec<_> = read.space().queued().collect();
    waiting.sort_unstable();
    (read.store().end(), read.space().free().collect(), waiting, read.dropped().collect())
}

/// A commit's work: puts, a value in pages of its own, deletes one at a time and by range, and a tree grown or
/// dropped, so that it takes, gives back, queues and drops.
fn work(db: &mut Db<Stops>, c: u64) {
    let row = |n: u64| format!("row/{n:06}").into_bytes();
    for n in 0..300 {
        db.put(b"t", &row((c * 211 + n) % 2_000), &vec![c as u8; 80 + (n % 7) as usize * 30]).expect("a write is open");
    }
    db.put(b"t", b"spilled", &vec![c as u8; 20_000]).expect("a write is open");
    for n in 0..60 {
        db.delete(b"t", &row((c * 97 + n * 5) % 2_000)).expect("a write is open");
    }
    let range =
        (std::ops::Bound::Included(row(c * 300 % 2_000)), std::ops::Bound::Excluded(row(c * 300 % 2_000 + 150)));
    db.delete_range(b"t", &range).expect("a write is open");
    match c % 2 {
        0 => (0..800).for_each(|n| _ = db.put(b"big", &row(n), &[c as u8; 150]).expect("a write is open")),
        _ => _ = db.drop_tree(b"big").expect("a write is open"),
    }
}

/// The commits before the one stopped: rows in hundreds of leaves, then one of every seventy deleted, so that what
/// is free lies in hundreds of extents, and then a commit of the ordinary work.
fn before(db: &mut Db<Stops>, c: u64) {
    let row = |n: u64| format!("scattered/{n:06}").into_bytes();
    match c {
        0 => (0..20_000).for_each(|n| _ = db.put(b"s", &row(n), &[7; 100]).expect("a write is open")),
        1 => (0..20_000).step_by(70).for_each(|n| _ = db.delete(b"s", &row(n)).expect("a write is open")),
        _ => work(db, c),
    }
}

/// The commit that is stopped: the ordinary work, and a row deleted from every other leaf of the scattered rows, so
/// that what it says of the space takes more than one page of the chain, and a stop can come between two of them.
fn stopped_work(db: &mut Db<Stops>) {
    work(db, 3);
    (35..20_000).step_by(70).for_each(|n| _ = db.delete(b"s", format!("scattered/{n:06}").as_bytes()).expect("open"));
}

#[test]
fn a_commit_stopped_at_any_call_and_abandoned_leaves_a_space_the_next_commit_says_rightly() {
    let (mut stopped, mut after_a_chain_page) = (0, 0);
    let when = |after: bool| if after { "after" } else { "before" };
    // The commits before the one stopped are made once, and each stop begins from a copy of the file they leave,
    // their newest followed, as another process's write would begin.
    let mut made = Db::create(Stops::new(Sim::new()), PAGE, WHICH).expect("it is made");
    for c in 0..3 {
        made.begin().expect("no write is open");
        before(&mut made, c);
        made.commit().expect("it is committed");
    }
    let followed = made.seq(At::Newest).expect("it is there");
    let root = made.root(At::Newest).expect("it is there").map(|root| (root.child, root.height));
    let space = made.space_of(At::Newest).expect("it is there");
    made.begin().expect("no write is open");
    let seq = made.seq(At::Writing).expect("a write is open");
    let file = made.store().file().sim.bytes().to_vec();
    for after in [false, true] {
        for at in 0.. {
            let mut sim = Sim::new();
            sim.grow(file.len() as u64).expect("it grows");
            sim.write(0, &file).expect("it is written");
            let mut db = Db::open(Stops::new(sim)).expect("it opens");
            db.follow(followed, root, space).expect("it follows");
            db.begin_as(seq).expect("no write is open");
            stopped_work(&mut db);
            db.store().file().after.set(after);
            db.store().file().left.set(at);
            let committed = catch_unwind(AssertUnwindSafe(|| db.commit()));
            db.store().file().left.set(NEVER);
            if let Ok(committed) = committed {
                // Every call the commit makes has been stopped at.
                committed.expect("it is committed");
                break;
            }
            stopped += 1;
            // A chain page the stopped commit wrote, stamped with its number.
            let bytes = db.store().file().sim.bytes();
            let chained = bytes.chunks(PAGE as usize).any(|page| space::read(page).is_ok_and(|read| read.stamp == seq));
            after_a_chain_page += usize::from(chained);
            db.abandon();
            db.follow(followed, root, space).expect("it follows");
            assert_eq!(writers(&db), fresh(&db), "stopped {} call {at}: followed", when(after));
            db.begin_as(seq).expect("no write is open");
            stopped_work(&mut db);
            db.commit().unwrap_or_else(|refused| panic!("stopped {} call {at}: {refused:?}", when(after)));
            assert_eq!(writers(&db), fresh(&db), "stopped {} call {at}: the commit after", when(after));
            assert_eq!(db.verify(Seq::NONE), Ok(()), "stopped {} call {at}", when(after));
        }
    }
    assert!(stopped > 10 && after_a_chain_page > 0, "{stopped} stops, {after_a_chain_page} after a chain page");
    eprintln!(
        "abandoned: a commit stopped {stopped} times, before and after each call, {after_a_chain_page} after a chain page"
    );
}
