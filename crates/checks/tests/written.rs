//! What a write asks of the file for the pages it changes (`cost.page-written-once`), over drawn writes: puts, puts
//! over and deletes, some values long enough for pages of their own, and some writes large enough to spill before
//! they commit, on a file their commits have broken up.
//!
//! A write's calls to the data file are taken in steps: each put, in which it may spill, and its commit. In every
//! step a page is written at most once, and pages that lie one after another are given in one call: no two calls of
//! a step meet. Every page written with a sum was summed once since it was last written, a read's own sum of a page
//! it reads, which holds the page to its checksum, apart.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use hardwood_checks::Drawn;
use hardwood_format::page;
use hardwood_kernel::system::{Fault, File};
use hardwood_kernel::tree::Db;
use hardwood_sim::Sim;

const WHICH: [u8; 16] = *b"written but once";
const PAGE: usize = 4096;
const SEEDS: u64 = 6;
const COMMITS: u64 = 60;

/// What the file was asked, by step.
#[derive(Default)]
struct Log {
    /// The step the write is in.
    step: u64,
    /// Each call that wrote whole pages: its step, its first page and how many.
    calls: Vec<(u64, u64, u64)>,
    /// What was summed since it was last written, by the bytes summed.
    summed: HashMap<Vec<u8>, u64>,
    /// Pages read whole and not yet summed, by the bytes past their sum: the sum a read makes to hold a page to its
    /// checksum is the read's, not one a write makes of a page it writes.
    read: HashMap<Vec<u8>, u64>,
    /// Pages written with a sum, and of them those not summed exactly once since they were last written.
    sealed: u64,
    not_once: Vec<(u64, u64)>,
}

/// The data file, its calls kept in a log the check reads.
struct Logged {
    sim: Sim,
    log: Rc<RefCell<Log>>,
}

impl File for Logged {
    fn len(&self) -> u64 {
        self.sim.len()
    }
    fn copy_out(&self, at: u64, into: &mut [u8]) -> Result<(), Fault> {
        self.sim.copy_out(at, into)?;
        if at.is_multiple_of(PAGE as u64) && into.len().is_multiple_of(PAGE) {
            let mut log = self.log.borrow_mut();
            for page in into.chunks(PAGE) {
                *log.read.entry(page[8..].to_vec()).or_default() += 1;
            }
        }
        Ok(())
    }
    fn compare(&self, at: u64, len: usize, with: &[u8]) -> Result<Ordering, Fault> {
        self.sim.compare(at, len, with)
    }
    fn crc32c(&self, before: u32, input: &[u8]) -> u32 {
        // A page is summed in parts: its first four bytes, four zeros for its sum, and the rest in one.
        if input.len() == PAGE - 8 {
            let mut log = self.log.borrow_mut();
            match log.read.get_mut(input) {
                Some(reads) => {
                    *reads -= 1;
                    if *reads == 0 {
                        log.read.remove(input);
                    }
                }
                None => *log.summed.entry(input.to_vec()).or_default() += 1,
            }
        }
        self.sim.crc32c(before, input)
    }
    fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
        if at.is_multiple_of(PAGE as u64) && bytes.len().is_multiple_of(PAGE) {
            let mut log = self.log.borrow_mut();
            let (step, first) = (log.step, at / PAGE as u64);
            log.calls.push((step, first, (bytes.len() / PAGE) as u64));

            for (n, written) in bytes.chunks(PAGE).enumerate() {
                // A page with a sum is one whose sum is its bytes': a value's pages carry none.
                if page::check(written).is_ok() {
                    let times = log.summed.remove(&written[8..]).unwrap_or(0);
                    log.sealed += 1;
                    if times != 1 {
                        log.not_once.push((first + n as u64, times));
                    }
                }
            }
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

/// What one write's steps asked that the claim forbids: a page written twice in a step, and two calls of a step that
/// meet. Empty when it holds.
fn forbidden(calls: &[(u64, u64, u64)]) -> Vec<String> {
    let mut found = Vec::new();
    let mut steps: BTreeMap<u64, Vec<(u64, u64)>> = BTreeMap::new();
    for &(step, first, pages) in calls {
        steps.entry(step).or_default().push((first, pages));
    }
    for (step, mut calls) in steps {
        calls.sort_unstable();
        let mut times: BTreeMap<u64, u64> = BTreeMap::new();
        for &(first, pages) in &calls {
            (first..first + pages).for_each(|page| *times.entry(page).or_default() += 1);
        }
        found.extend(
            times.iter().filter(|(_, n)| **n > 1).map(|(page, n)| format!("step {step}: page {page} {n} times")),
        );
        for pair in calls.windows(2) {
            let ((a, a_pages), (b, _)) = (pair[0], pair[1]);
            if a + a_pages == b {
                found.push(format!("step {step}: calls at {a} ({a_pages} pages) and at {b} meet"));
            }
        }
    }
    found
}

fn row(n: u64) -> Vec<u8> {
    format!("row/{n:06}").into_bytes()
}

/// Every write of drawn commits, each step of it asking no page twice and no two calls that meet, and every page with
/// a sum summed once since it was last written. Some writes spill: more than a write keeps in memory.
// holds: cost.page-written-once
#[test]
fn a_write_writes_each_page_once_a_step_summed_once_in_a_call_for_each_run() {
    let mut spills = 0;
    for seed in 0..SEEDS {
        let log = Rc::new(RefCell::new(Log::default()));
        let file = Logged { sim: Sim::new(), log: Rc::clone(&log) };
        let mut db = Db::create(file, PAGE as u32, WHICH).expect("an empty file takes a database");
        // A write spills past 64 pages in memory, not the 4,096 a database has by default: the big writes spill.
        db.set_bound(64);
        let mut drawn = Drawn::new(seed);
        for commit in 0..COMMITS {
            let at = format!("seed {seed}, commit {commit}");
            {
                let mut log = log.borrow_mut();
                log.calls.clear();
                log.step = 0;
            }
            let step = |log: &Rc<RefCell<Log>>| log.borrow_mut().step += 1;
            db.begin().expect("no write is open");
            let base = drawn.below(4_000);
            for n in 0..drawn.below(500) {
                let len = if drawn.once_in(20) { 3_000 + drawn.below(9_000) } else { 40 + drawn.below(200) };
                step(&log);
                db.put(b"t", &row(base + n), &vec![commit as u8; len as usize]).expect("a write is open");
            }
            for _ in 0..drawn.below(200) {
                step(&log);
                db.delete(b"t", &row(drawn.below(4_000))).expect("a write is open");
            }
            if drawn.once_in(4) {
                for n in 0..6_000 {
                    step(&log);
                    db.put(b"big", &row(n), &[commit as u8; 300]).expect("a write is open");
                }
                spills += u64::from(!db.spilled_pages().is_empty());
            }
            step(&log);
            db.commit().expect("it is committed");
            let log = log.borrow();
            assert_eq!(forbidden(&log.calls), Vec::<String>::new(), "{at}");
            assert_eq!(log.not_once, [], "{at}: pages with a sum not summed once since last written");
        }
        assert!(log.borrow().sealed > 0, "seed {seed}: pages with a sum were written");
    }
    assert!(spills >= SEEDS, "writes spilled {spills} times in {SEEDS} seeds");
}
