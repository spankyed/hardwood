//! What a run of commits costs is bounded by what it changed, and not by the file (`cost.run-by-what-it-changed`),
//! counted from outside the kernel where it can be: the pages written and the sums taken are what the data file is
//! asked, and what was changed is what this check asked for. Only what the file does not say is the kernel's own
//! count (`Db::costs`): the rows hashed, the free extents looked at, and of them those made free that waited and
//! those a drop put in the queue.
//!
//! One run of commits, drawn once, is made on files of a thousand, ten thousand and a hundred thousand rows, each with
//! what is free in few extents and in many. Each commit puts `k` rows new, puts `k` over and deletes `k`, `k` one,
//! ten or a hundred; one puts a table of two thousand rows, a later one drops it, and one deletes a range of rows.
//! A snapshot is held across forty commits, twice, so that what they stop using waits until it is let go.
//!
//! The figures were written before the first reading:
//!
//! - **What was changed**, `U`: each row changed, a dropped table's and a deleted range's rows each counted, times
//!   the height of a path to it, bounded by `1 + ⌈log₁₆ n⌉` for a file of `n` rows (a branch holds far more than
//!   sixteen children, and a leaf far more than one row).
//! - **Pages written** are no more than `2·U`.
//! - **Sums taken** are no fewer than the pages written with a sum, so that a sum this does not count fails here
//!   and not silently below (added on review, 2026-12-11).
//! - **Sums taken**, of pages written and of pages read, are no more than `3·U` and two for each extent walked.
//! - **Rows hashed** are no more than 128 for each page written.
//! - **Extents looked at** are no more than eight for each page written and sixteen for each commit, five for each
//!   extent made free that waited, and `3·256` for each page written, for what a commit that begins the space's chain
//!   again finds whole in each round: the chain's pages are pages written, and each says 256 extents at most.
//! - **Extents made free** are no more than two for each page written, those walked, and 256 for each page of the
//!   chain's whole once.
//! - **Not by the file**: the same run's pages written and sums taken on the file of a hundred thousand rows are no
//!   more than one and a half times those on the file of a thousand, for each step of height between them; and so
//!   between few free extents and many on files of the same rows.
//!
//! Planted (2026-12-11), each in a copy of the kernel and reversed: a commit that begins the space's chain again every
//! time fails the pages written on many free extents against few; a release that looks at every extent waiting fails
//! commit 16's looks; rounds that go on past the one that fits fail the rounds at commit 0. A take that cuts its pages
//! from the middle of an extent and not its head passes, and the claim allows it: each take still changes at most two
//! extents, so what a commit costs stays within a constant of what it changed. It would bear only on the rounds of a
//! chain of over 117 pages, which no commit here comes near.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::ops::Bound;
use std::rc::Rc;

use hardwood_checks::Drawn;
use hardwood_format::page;
use hardwood_kernel::system::{Fault, File};
use hardwood_kernel::tree::{Costs, Db};
use hardwood_sim::Sim;

const WHICH: [u8; 16] = *b"by what changed!";
const PAGE: usize = 4096;
const COMMITS: u64 = 120;

/// What the data file was asked: pages written whole, and pages summed whole.
#[derive(Default, Clone, Copy, Debug)]
struct Asked {
    written: u64,
    summed: u64,
    /// Of the pages written, the space chain's: those of kind `Space`.
    chain: u64,
    /// Of the pages written, those that carry a sum: a value's own pages carry none.
    sealed: u64,
}

/// The data file, what it is asked counted.
struct Counted {
    sim: Sim,
    asked: Rc<RefCell<Asked>>,
}

impl File for Counted {
    fn len(&self) -> u64 {
        self.sim.len()
    }
    fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
        self.sim.copy_out(at, into)
    }
    fn compare(&self, at: u64, len: usize, with: &[u8]) -> Result<Ordering, Fault> {
        self.sim.compare(at, len, with)
    }
    fn crc32c(&self, before: u32, input: &[u8]) -> u32 {
        // A page is summed in parts: its first four bytes, four zeros for its sum, and the rest in one.
        if input.len() == PAGE - 8 {
            self.asked.borrow_mut().summed += 1;
        }
        self.sim.crc32c(before, input)
    }
    fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
        if at.is_multiple_of(PAGE as u64) && bytes.len().is_multiple_of(PAGE) {
            let mut asked = self.asked.borrow_mut();
            asked.written += (bytes.len() / PAGE) as u64;
            asked.chain += bytes
                .chunks(PAGE)
                .filter(|page| page::Header::read(page).is_ok_and(|header| header.kind == page::Kind::Space))
                .count() as u64;
            asked.sealed += bytes.chunks(PAGE).filter(|page| page::check(page).is_ok()).count() as u64;
        }
        self.sim.write(at, bytes)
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
    fn syncs(&self) -> bool {
        self.sim.syncs()
    }
}

fn row(n: u64) -> Vec<u8> {
    format!("row/{n:08}").into_bytes()
}

/// The height a path to a row of a file of `rows` rows has at most, as the figures say it.
fn height(rows: u64) -> u64 {
    1 + u64::from((0..).find(|e| 16_u64.pow(*e) >= rows.max(1)).expect("a power of sixteen is past it"))
}

/// A database of `rows` rows in table `t`, the rows this check knows are there, and what is free in few extents or,
/// by deleting every seventh row and then putting rows at random over three hundred commits, in many.
fn shaped(rows: u64, many: bool) -> (Db<Counted>, Rc<RefCell<Asked>>, BTreeSet<u64>) {
    let asked = Rc::new(RefCell::new(Asked::default()));
    let file = Counted { sim: Sim::new(), asked: Rc::clone(&asked) };
    let mut db = Db::create(file, PAGE as u32, WHICH).expect("an empty file takes a database");
    let mut there = BTreeSet::new();
    for chunk in 0..rows.div_ceil(5_000) {
        db.begin().expect("no write is open");
        for n in chunk * 5_000..((chunk + 1) * 5_000).min(rows) {
            db.put(b"t", &row(n), &[n as u8; 100]).expect("a write is open");
            there.insert(n);
        }
        db.commit().expect("it is committed");
    }
    if many {
        db.begin().expect("no write is open");
        for n in (0..rows).step_by(7) {
            db.delete(b"t", &row(n)).expect("a write is open");
            there.remove(&n);
        }
        db.commit().expect("it is committed");
        let mut drawn = Drawn::new(rows);
        for _ in 0..300 {
            db.begin().expect("no write is open");
            for _ in 0..5 {
                let n = drawn.below(rows);
                db.put(b"t", &row(n), &vec![n as u8; 60 + drawn.below(120) as usize]).expect("a write is open");
                there.insert(n);
            }
            db.commit().expect("it is committed");
        }
    }
    (db, asked, there)
}

/// What one commit of the run does, drawn once for every file.
#[derive(Clone, Copy)]
enum Step {
    /// `k` rows put new, `k` put over and `k` deleted, of rows drawn from what the file holds by where they fall.
    Rows { k: u64, at: u64 },
    /// A table of this many rows put.
    Table(u64),
    /// That table dropped.
    Drop,
    /// The rows of `t` from where `at` falls, this many of them, deleted as a range.
    Range { at: u64, rows: u64 },
}

fn run() -> Vec<Step> {
    let mut drawn = Drawn::new(7);
    (0..COMMITS)
        .map(|commit| match commit {
            30 => Step::Table(2_000),
            60 => Step::Drop,
            90 => Step::Range { at: drawn.below(1_000), rows: 500 },
            _ => Step::Rows { k: [1, 10, 100][drawn.below(3) as usize], at: drawn.below(1_000) },
        })
        .collect()
}

/// What a run cost on one file.
#[derive(Default, Debug)]
struct Cost {
    /// What was changed, as the figures count it: rows changed, times the height.
    changed: u64,
    written: u64,
    summed: u64,
    hashed: u64,
    looked: u64,
    released: u64,
    walked: u64,
    /// Pages written that carry a sum.
    sealed: u64,
    /// The most chain pages a commit that began the chain again wrote: the chain whole.
    whole: u64,
}

/// The row `at` thousandths of the way through what is there, or the first past it.
fn among(there: &BTreeSet<u64>, at: u64) -> u64 {
    let nth = (there.len() as u64 * at / 1_000) as usize;
    *there.iter().nth(nth.min(there.len().saturating_sub(1))).expect("rows are there")
}

/// Make the run on a file of `rows` rows shaped as `many` says, and say what it cost.
fn ran(rows: u64, many: bool) -> Cost {
    let (mut db, asked, mut there) = shaped(rows, many);
    let h = height(rows);
    let before = (*asked.borrow(), db.costs());
    let mut changed = 0;
    let mut fresh = rows;
    let mut at_commit = before;
    let mut whole = 0;
    let mut held = None;
    for (commit, step) in run().into_iter().enumerate() {
        // A snapshot held across forty commits, twice, so that what they stop using waits, and is made free at once
        // when it is let go: the pages that wait are among what the cost is not to grow with.
        match commit {
            10 | 70 => held = Some(db.hold()),
            50 | 110 => db.let_go(held.take().expect("one is held")).expect("it is held"),
            _ => {}
        }
        db.begin().expect("no write is open");
        match step {
            Step::Rows { k, at } => {
                for _ in 0..k {
                    db.put(b"t", &row(fresh), &[1; 100]).expect("a write is open");
                    there.insert(fresh);
                    fresh += 1;
                }
                let from = among(&there, at);
                let over: Vec<u64> = there.range(from..).take(k as usize).copied().collect();
                for &n in &over {
                    db.put(b"t", &row(n), &[2; 100]).expect("a write is open");
                }
                let gone: Vec<u64> = there.range(from..).skip(k as usize).take(k as usize).copied().collect();
                for &n in &gone {
                    assert!(db.delete(b"t", &row(n)).expect("a write is open"), "row {n} was there");
                    there.remove(&n);
                }
                changed += k + over.len() as u64 + gone.len() as u64;
            }
            Step::Table(n) => {
                for m in 0..n {
                    db.put(b"d", &row(m), &[3; 100]).expect("a write is open");
                }
                changed += n;
            }
            Step::Drop => {
                assert!(db.drop_tree(b"d").expect("a write is open"), "the table was there");
                changed += 2_000;
            }
            Step::Range { at, rows: n } => {
                let from = among(&there, at);
                let gone: Vec<u64> = there.range(from..).take(n as usize).copied().collect();
                let range = (Bound::Included(row(gone[0])), Bound::Included(row(*gone.last().expect("rows go"))));
                let deleted = db.delete_range(b"t", &range).expect("a write is open");
                assert_eq!(deleted, gone.len() as u64, "the range deleted the rows in it");
                gone.iter().for_each(|n| _ = there.remove(n));
                changed += deleted;
            }
        }
        db.commit().expect("it is committed");
        let (now, costs) = (*asked.borrow(), db.costs());
        each(&at_commit, (now, costs), db.chain_rounds(), &format!("{rows} rows, many {many}, commit {commit}"));
        if costs.chains_begun_again > at_commit.1.chains_begun_again {
            whole = whole.max(now.chain - at_commit.0.chain);
        }
        at_commit = (now, costs);
    }
    let (now, costs) = (*asked.borrow(), db.costs());
    Cost {
        changed: changed * h,
        written: now.written - before.0.written,
        summed: now.summed - before.0.summed,
        hashed: costs.rows_hashed - before.1.rows_hashed,
        looked: costs.extents_looked_at - before.1.extents_looked_at,
        released: costs.extents_released - before.1.extents_released,
        walked: costs.extents_walked - before.1.extents_walked,
        sealed: now.sealed - before.0.sealed,
        whole,
    }
}

/// What each commit is held to, written before the second reading, from the chain's rule (`chain.rs`, `ROUNDS`) and
/// not from the first: a commit that does not begin the space's chain again looks at no more than eight free extents
/// for each page it writes and sixteen more, and five for each extent it makes free of what commits before it stopped
/// using; one that begins it again looks besides at what the chain pages it writes can say, 256 extents a page, in
/// each round of taking them. The rounds are no more than `3 + ⌈log₁₁₇ p⌉` for a first round of `p` pages.
fn each(before: &(Asked, Costs), after: (Asked, Costs), rounds: (u64, u64), at: &str) {
    let ((was, costs), (now, then)) = (before, after);
    let written = now.written - was.written;
    let chain = now.chain - was.chain;
    let looked = then.extents_looked_at - costs.extents_looked_at;
    let released = then.extents_released - costs.extents_released;
    let again = then.chains_begun_again > costs.chains_begun_again;
    let (rounds, first) = rounds;
    let log = (0..).find(|e| 117_u64.pow(*e) >= first.max(1)).expect("a power of the base is past it");
    assert!(rounds <= 3 + u64::from(log), "{at}: {rounds} rounds, the first taking {first} pages");
    let whole = if again { rounds * 256 * chain } else { 0 };
    assert!(
        looked <= 8 * written + 16 + 5 * released + whole,
        "{at}: {looked} extents looked at, {written} pages written, {chain} of them the chain's, {released} made free, \
         begun again {again}"
    );
}

/// What the figures hold each run to.
fn held(cost: &Cost, at: &str) {
    let Cost { changed, written, summed, hashed, looked, released, walked, sealed, whole } = *cost;
    // The sums are counted where the file is asked for them, so a sum taken otherwise than this counts would count
    // nothing, and every bound on them would pass: every page written with a sum is summed (the reviewer, on #377).
    assert!(sealed > 0 && summed >= sealed, "{at}: {summed} sums for {sealed} pages written with a sum");
    assert!(written <= 2 * changed, "{at}: {written} pages written for {changed} changed");
    assert!(summed <= 3 * changed + 2 * walked, "{at}: {summed} sums for {changed} changed, {walked} walked");
    assert!(hashed <= 128 * written, "{at}: {hashed} rows hashed for {written} pages written");
    assert!(
        looked <= 8 * written + 16 * COMMITS + 5 * released + 3 * 256 * written,
        "{at}: {looked} extents looked at for {written} pages written, {released} made free"
    );
    assert!(
        released <= 2 * written + walked + 256 * whole,
        "{at}: {released} made free, {written} written, {walked} walked, the chain whole in {whole} pages"
    );
}

/// One run of commits on files of a thousand, ten thousand and a hundred thousand rows, with what is free in few
/// extents and in many: each run's cost bounded by what it changed, and the cost on the largest file and on many
/// free extents no more than the height between them allows.
// holds: cost.run-by-what-it-changed
#[test]
fn a_run_of_commits_costs_what_it_changed_whatever_the_file() {
    let sizes = [1_000, 10_000, 100_000];
    let mut costs = Vec::new();
    for rows in sizes {
        for many in [false, true] {
            let at = format!("{rows} rows, {} free extents", if many { "many" } else { "few" });
            let cost = ran(rows, many);
            eprintln!("{at}: {cost:?}");
            held(&cost, &at);
            costs.push(((rows, many), cost));
        }
    }
    let of = |rows: u64, many: bool| &costs.iter().find(|(shape, _)| *shape == (rows, many)).expect("it ran").1;
    for many in [false, true] {
        let (small, large) = (of(1_000, many), of(100_000, many));
        let steps = height(100_000) - height(1_000);
        let allowed = |small: u64| small * 3_u64.pow(steps as u32) / 2_u64.pow(steps as u32);
        assert!(large.written <= allowed(small.written), "written: {} against {}", large.written, small.written);
        assert!(large.summed <= allowed(small.summed), "summed: {} against {}", large.summed, small.summed);
    }
    for rows in sizes {
        let (few, many) = (of(rows, false), of(rows, true));
        assert!(
            many.written * 2 <= few.written * 3,
            "{rows} rows: written {} with many, {} with few",
            many.written,
            few.written
        );
        assert!(
            many.summed * 2 <= few.summed * 3,
            "{rows} rows: summed {} with many, {} with few",
            many.summed,
            few.summed
        );
    }
}
