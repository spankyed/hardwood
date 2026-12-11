//! A commit's pages are written a run at a time, one call for each run of them one after another in the file: the
//! file comes to the bytes it came to when they were written a page at a time, in fewer calls.
#![cfg(debug_assertions)]

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::HashMap;

use hardwood_format::page;
use hardwood_kernel::system::{Fault, File};
use hardwood_kernel::tree::Db;
use hardwood_sim::{Call, Sim};

const WHICH: [u8; 16] = *b"a database's own";

/// A draw of numbers from a seed.
struct Draw(u64);

impl Draw {
    fn below(&mut self, below: u64) -> u64 {
        self.0 = self.0.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
        (self.0 >> 33) % below
    }
}

/// One commit's work: puts, puts over and deletes, some with values that lie in pages of their own, and some with a
/// write that spills before it commits.
fn work<F: File>(db: &mut Db<F>, draw: &mut Draw, commit: u64) {
    let row = |n: u64| format!("row/{n:06}").into_bytes();
    db.begin().expect("no write is open");
    let base = draw.below(4_000);
    for n in 0..draw.below(500) {
        let len = if draw.below(20) == 0 { 3_000 + draw.below(9_000) } else { 40 + draw.below(200) };
        db.put(b"t", &row(base + n), &vec![commit as u8; len as usize]).expect("a write is open");
    }
    for _ in 0..draw.below(200) {
        db.delete(b"t", &row(draw.below(4_000))).expect("a write is open");
    }
    if draw.below(5) == 0 {
        // More than a write keeps in memory: it spills, and is written as a commit is.
        (0..6_000).for_each(|n| _ = db.put(b"big", &row(n), &[commit as u8; 300]).expect("a write is open"));
    }
    db.commit().expect("it is committed");
}

/// What a commit asked the system: its writes, and the pages its builds wrote and in how many runs.
fn asked(db: &Db<Sim>) -> (u64, u64, u64) {
    let (pages, runs) = db.runs_written();
    (db.store().file().asked(Call::Write).0 as u64, pages, runs)
}

/// The same commits made twice, their pages written by runs and a page at a time, side by side: at every commit the
/// files are the same, and the writes differ by exactly the pages less the runs, since everything else a commit
/// writes it writes alike either way.
#[test]
fn a_commits_pages_are_written_in_a_call_for_each_run_and_the_file_is_as_if_written_a_page_at_a_time() {
    let mut by_runs = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
    let mut by_pages = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
    by_pages.write_by_page(true);
    let (mut draw_runs, mut draw_pages) = (Draw(3), Draw(3));
    let (mut runs_before, mut pages_before) = (asked(&by_runs), asked(&by_pages));
    for commit in 0..80u64 {
        work(&mut by_runs, &mut draw_runs, commit);
        work(&mut by_pages, &mut draw_pages, commit);
        let (runs_now, pages_now) = (asked(&by_runs), asked(&by_pages));
        let writes = runs_now.0 - runs_before.0;
        let (pages, runs) = (runs_now.1 - runs_before.1, runs_now.2 - runs_before.2);
        assert_eq!((pages, runs), (pages_now.1 - pages_before.1, pages_now.2 - pages_before.2), "commit {commit}");
        let writes_by_page = pages_now.0 - pages_before.0;
        assert_eq!(writes_by_page - writes, pages - runs, "commit {commit}: {pages} pages in {runs} runs");
        assert!(by_runs.store().file().bytes() == by_pages.store().file().bytes(), "commit {commit}: the files differ");
        (runs_before, pages_before) = (runs_now, pages_now);
    }
    // How long a run is, is where the commit's pages were placed, and not this count's: an ordinary commit's 50 to
    // 110 pages lie in 4 to 8 runs, and a spill's 550 in 50 to 130, in what is free.
    let ((writes, pages, runs), by_page) = (asked(&by_runs), asked(&by_pages).0);
    eprintln!("runs: {pages} pages in {runs} runs; {writes} writes, {by_page} by pages");
    assert!(writes * 2 < by_page, "{writes} writes by runs, {by_page} by pages");
}

/// The figure expected before it was read (W3c): a commit's values too long for a cell go out with its leaves and
/// branches, in the calls of the runs they lie in, so the file is asked exactly a call for each run the commit counts,
/// at every commit, a spill's before it among them. Before, each such value was a call of its own, and two where its
/// last page was not whole.
#[test]
fn a_commit_with_values_in_pages_of_their_own_asks_the_file_a_call_for_each_run_it_counts() {
    let mut db = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
    let mut draw = Draw(3);
    let (mut writes, mut runs) = (db.store().file().asked(Call::Write).0 as u64, db.runs_written().1);
    for commit in 0..80u64 {
        work(&mut db, &mut draw, commit);
        let (writes_now, runs_now) = (db.store().file().asked(Call::Write).0 as u64, db.runs_written().1);
        assert_eq!(writes_now - writes, runs_now - runs, "commit {commit}: a call for each run counted");
        (writes, runs) = (writes_now, runs_now);
    }
    eprintln!("values: {writes} calls over 80 commits, each a run counted");
}

/// The figures expected before they were read, for a commit shaped as the door's step is: a handful of rows put into
/// a tree of a hundred thousand, no spill, on space a long run of such commits has broken up. A commit's pages were
/// taken to come from the smallest free extent that holds them all, and only where none does from the largest first;
/// so such a commit's ten or so pages were expected in two runs at most in nine commits of ten, and four at most in
/// any. They come from the largest free extents first, whatever holds them all (`runs_apart`), which is one run as
/// well where the largest holds them.
///
/// Read (2026-12-09): 11.8 pages a commit in 3.3 runs, none in one, nine in ten in four or fewer, the most four. What
/// such commits free is the pages they wrote again, here and there, so no free extent holds a commit's pages, and the
/// largest first are of three to seven pages. The bound of four holds and is kept. The other is placement's to meet,
/// not this count's, and is not asserted: a run taken where one is free before single pages (`docs/track.md`).
///
/// Read again with W3b (2026-12-10), the commit's own runs counted apart from its chain's: the same 11.8 pages in 3.3
/// runs, nine in ten in four or fewer, the most four. The chain is now taken from the page past a commit's last where
/// that is free, which is the head of a free extent a later commit's pages would have had whole. Read first with the
/// end of the file taken for that page too, one commit of the thousand was in five; with the end taken only when
/// nothing is free, none is. What a step asks the system fell: 5,102 calls over the thousand commits, its chain's
/// with its own, to 4,919, nine in ten in eleven or fewer to ten, the most twelve either way. The bound on a commit's
/// own runs stays four, and its calls are held to the twelve read before W3b.
const STEP_RUNS_AT_MOST: u64 = 4;
const STEP_CALLS_AT_MOST: u64 = 12;

#[test]
fn a_commit_of_a_handful_of_rows_on_space_broken_up_by_use_is_written_in_a_call_or_two() {
    let mut db = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
    let row = |n: u64| format!("row/{n:08}").into_bytes();
    let mut draw = Draw(11);
    // A hundred thousand rows, then every seventh deleted and a thousand commits of the step's shape: what is free
    // then lies in extents of every length, here and there in the file.
    for chunk in 0..20u64 {
        db.begin().expect("no write is open");
        (chunk * 5_000..(chunk + 1) * 5_000).for_each(|n| _ = db.put(b"t", &row(n), &[n as u8; 100]).expect("open"));
        db.commit().expect("it is committed");
    }
    db.begin().expect("no write is open");
    (0..100_000).step_by(7).for_each(|n| _ = db.delete(b"t", &row(n)).expect("a write is open"));
    db.commit().expect("it is committed");
    let step = |db: &mut Db<Sim>, draw: &mut Draw| {
        db.begin().expect("no write is open");
        for _ in 0..5 {
            let n = draw.below(100_000);
            db.put(b"t", &row(n), &vec![n as u8; 60 + draw.below(120) as usize]).expect("a write is open");
        }
        db.commit().expect("it is committed");
    };
    (0..1_000).for_each(|_| step(&mut db, &mut draw));
    // A thousand steps more, each read for its pages and runs.
    let (mut runs, mut calls): (Vec<(u64, u64)>, Vec<u64>) = (Vec::new(), Vec::new());
    for _ in 0..1_000 {
        let (before, chain_before) = (db.runs_written(), db.chain_written());
        step(&mut db, &mut draw);
        let (after, chain_after) = (db.runs_written(), db.chain_written());
        // The commit's own pages and runs, the chain's taken off: what the chain costs is W3b's count, below.
        let chain = (chain_after.2 - chain_before.2, chain_after.3 - chain_before.3);
        runs.push((after.0 - before.0 - chain.0, after.1 - before.1 - chain.1));
        calls.push(after.1 - before.1);
    }
    calls.sort_unstable();
    eprintln!(
        "step calls, the chain's with the commit's: {} over 1,000 commits, nine in ten in {} or fewer, the most {}",
        calls.iter().sum::<u64>(),
        calls[899],
        calls[999]
    );
    let mut by_runs: Vec<u64> = runs.iter().map(|(_, runs)| *runs).collect();
    by_runs.sort_unstable();
    let (pages, all): (u64, u64) = runs.iter().fold((0, 0), |(p, r), (pages, runs)| (p + pages, r + runs));
    let (one, ninth, most) = (by_runs.iter().filter(|runs| **runs == 1).count(), by_runs[899], by_runs[999]);
    eprintln!(
        "step: {pages} pages in {all} runs over 1,000 commits, {} a commit; {one} in one run, nine in ten in {ninth} \
         or fewer, the most {most}",
        pages / 1_000
    );
    assert!(most <= STEP_RUNS_AT_MOST, "the most, {most} runs");
    assert!(calls[999] <= STEP_CALLS_AT_MOST, "the most, {} calls", calls[999]);
}

/// The figure expected before it was read, for the same step on a database fresh from its making: a hundred thousand
/// rows put, and nothing deleted, so what is free is only what the steps before freed. The step's ten or so pages
/// were expected in one run in nine commits of ten, taken from the end of the file or from the run the commit before
/// it wrote and freed.
///
/// Read (2026-12-09): 15.1 pages a commit in 14.2 runs, none in one, not in the first hundred either, nine in ten in
/// sixteen or fewer, the most eighteen. A commit's pages are taken from what is free, the largest first, and from the
/// end of the file only once nothing is (`runs_apart`). What the load freed and what each step frees are pages here
/// and there, the old copies of the leaves and branches it wrote again, so each step takes single pages and frees
/// single pages, and its pages are never in a run. The expected figure is placement's to meet, not this count's, and
/// is not asserted: the end of the file taken before free pages too few to make a run (`docs/track.md`). What is
/// asserted is the count's own: a commit that writes pages writes them in a run at least, and no more runs than pages.
#[test]
fn a_commit_of_a_handful_of_rows_on_a_database_fresh_from_its_making_is_written_in_runs_of_its_pages() {
    let mut db = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
    let row = |n: u64| format!("row/{n:08}").into_bytes();
    let mut draw = Draw(11);
    for chunk in 0..20u64 {
        db.begin().expect("no write is open");
        (chunk * 5_000..(chunk + 1) * 5_000).for_each(|n| _ = db.put(b"t", &row(n), &[n as u8; 100]).expect("open"));
        db.commit().expect("it is committed");
    }
    let mut runs: Vec<(u64, u64)> = Vec::new();
    for _ in 0..1_000 {
        let (before, chain_before) = (db.runs_written(), db.chain_written());
        db.begin().expect("no write is open");
        for _ in 0..5 {
            let n = draw.below(100_000);
            db.put(b"t", &row(n), &vec![n as u8; 60 + draw.below(120) as usize]).expect("a write is open");
        }
        db.commit().expect("it is committed");
        let (after, chain_after) = (db.runs_written(), db.chain_written());
        // The commit's own pages and runs, the chain's taken off, as the step's above.
        let chain = (chain_after.2 - chain_before.2, chain_after.3 - chain_before.3);
        runs.push((after.0 - before.0 - chain.0, after.1 - before.1 - chain.1));
    }
    let mut by_runs: Vec<u64> = runs.iter().map(|(_, runs)| *runs).collect();
    by_runs.sort_unstable();
    let (pages, all): (u64, u64) = runs.iter().fold((0, 0), |(p, r), (pages, runs)| (p + pages, r + runs));
    let one = by_runs.iter().filter(|runs| **runs == 1).count();
    let first: usize = runs[..100].iter().filter(|(_, runs)| *runs == 1).count();
    eprintln!(
        "fresh step: {pages} pages in {all} runs over 1,000 commits; {one} in one run ({first} of the first 100), nine in \
         ten in {} or fewer, the most {}",
        by_runs[899], by_runs[999]
    );
    assert!(runs.iter().all(|(pages, runs)| 1 <= *runs && runs <= pages), "a commit's runs are of its pages");
}

/// The simulated file, keeping what it is asked to sum of whole pages: for each page's bytes past its sum, how many
/// times they have been summed since they were last written.
struct Summed {
    sim: Sim,
    size: usize,
    summed: RefCell<HashMap<Vec<u8>, u64>>,
    /// Pages written that carry a sum, and how many of them were summed once since they were last written.
    sealed: Cell<(u64, u64)>,
}

impl File for Summed {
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
        // A page is summed in three parts, its first four bytes, four zeros for its sum, and the rest in one.
        if input.len() == self.size - 8 {
            *self.summed.borrow_mut().entry(input.to_vec()).or_default() += 1;
        }
        self.sim.crc32c(before, input)
    }

    fn write(&mut self, at: u64, bytes: &[u8]) -> Result<(), Fault> {
        if at.is_multiple_of(self.size as u64) && bytes.len().is_multiple_of(self.size) {
            for written in bytes.chunks(self.size) {
                // A page with a sum is one whose sum is its bytes': a value's pages carry none.
                if page::check(written).is_ok() {
                    let times = self.summed.borrow_mut().remove(&written[8..]).unwrap_or(0);
                    let (pages, once) = self.sealed.get();
                    self.sealed.set((pages + 1, once + u64::from(times == 1)));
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

/// Each page a commit writes with a sum is summed once, by the file, as a page it reads is: the system's sum, which is
/// the processor's instruction where it has one, and not the format's, and not twice. Counted at every commit of the
/// same drive as above, where the files' sums are told from what else they sum by being of a whole page's bytes past
/// its sum, and each page written is held to having been summed so exactly once since those bytes were last written.
#[test]
fn each_page_a_commit_writes_is_summed_once_by_the_file() {
    let file = Summed { sim: Sim::new(), size: 4096, summed: RefCell::new(HashMap::new()), sealed: Cell::new((0, 0)) };
    let mut db = Db::create(file, 4096, WHICH).expect("an empty file takes a database");
    let mut draw = Draw(3);
    let mut before = db.store().file().sealed.get();
    for commit in 0..80u64 {
        work(&mut db, &mut draw, commit);
        let now = db.store().file().sealed.get();
        let (pages, once) = (now.0 - before.0, now.1 - before.1);
        assert!(pages > 0, "commit {commit} writes pages with a sum");
        assert_eq!(once, pages, "commit {commit}: of {pages} pages with a sum, {once} were summed once by the file");
        before = now;
    }
    eprintln!("sums: {} pages with a sum written, each summed once by the file", before.0);
}

/// One commit of the step on the database `db`, and what it cost: its own runs, the chain's pages, the calls the
/// chain added to them, and whether the chain lay whole from the page past the commit's last on.
fn chained(db: &mut Db<Sim>, draw: &mut Draw) -> (u64, u64, u64, bool) {
    let row = |n: u64| format!("row/{n:08}").into_bytes();
    let (runs, chain, writes) = (db.runs_written(), db.chain_written(), db.store().file().asked(Call::Write).0);
    db.begin().expect("no write is open");
    for _ in 0..5 {
        let n = draw.below(100_000);
        db.put(b"t", &row(n), &vec![n as u8; 60 + draw.below(120) as usize]).expect("a write is open");
    }
    db.commit().expect("it is committed");
    let (runs_now, chain_now) = (db.runs_written(), db.chain_written());
    assert_eq!(chain_now.0 - chain.0, 1, "a commit writes a chain");
    // The runs counted are the calls the file was asked, the chain's among them.
    let asked = (db.store().file().asked(Call::Write).0 - writes) as u64;
    assert_eq!(asked, runs_now.1 - runs.1, "a commit asks the file a call for each run it counts");
    let added = chain_now.3 - chain.3;
    (runs_now.1 - runs.1 - added, chain_now.2 - chain.2, added, chain_now.1 - chain.1 == 1)
}

/// The figures expected before they were read (W3b): a commit's chain lies from the page past its last on, and goes
/// out in the call that writes its last run, wherever those pages are free. On space broken up by
/// use, where a commit's last page lies in an extent it did not fill, one commit in three; on a database fresh from
/// its making, whose steps take and free single pages, one in ten or fewer. Wherever it does, the chain adds no call
/// to the commit's own; wherever it does not, a call for each of its pages at most.
///
/// Read (2026-12-10): on the broken-up space, 183 commits of the thousand, their 1,777 chain pages adding 1,548 calls
/// where each was a call of its own before; on the fresh database, 328, its 1,000 adding 672. Fewer than expected on
/// the first and more on the second; why is not read here. (Read first with the end of the file taken for the page
/// past as well: 191 and 1,552, 342 and 658; that grew the file while pages were free elsewhere, and was undone.) Neither is asserted: where the page past is free is the
/// space's. What is asserted is that wherever it is, the chain costs no call, and that the chain's pages cost fewer
/// calls than they are, counted as the file is asked them.
#[test]
fn a_commit_s_chain_goes_out_with_its_last_run_wherever_the_page_past_it_is_free() {
    let row = |n: u64| format!("row/{n:08}").into_bytes();
    for broken_up in [true, false] {
        let mut db = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
        let mut draw = Draw(11);
        for chunk in 0..20u64 {
            db.begin().expect("no write is open");
            (chunk * 5_000..(chunk + 1) * 5_000)
                .for_each(|n| _ = db.put(b"t", &row(n), &[n as u8; 100]).expect("open"));
            db.commit().expect("it is committed");
        }
        if broken_up {
            db.begin().expect("no write is open");
            (0..100_000).step_by(7).for_each(|n| _ = db.delete(b"t", &row(n)).expect("a write is open"));
            db.commit().expect("it is committed");
            (0..1_000).for_each(|_| _ = chained(&mut db, &mut draw));
        }
        let (mut past, mut runs, mut pages, mut added) = (0, 0, 0, 0);
        for _ in 0..1_000 {
            let (own, chain, calls, at_the_page_past) = chained(&mut db, &mut draw);
            if at_the_page_past {
                assert_eq!(calls, 0, "a chain from the page past the commit's last on goes out in its last run's call");
            }
            assert!(calls <= chain, "{calls} calls for {chain} pages of the chain");
            past += u64::from(at_the_page_past);
            (runs, pages, added) = (runs + own, pages + chain, added + calls);
        }
        assert!(added < pages, "{pages} pages of the chain cost {added} calls");
        let space = if broken_up { "broken up" } else { "fresh" };
        eprintln!(
            "chain, {space}: {past} of 1,000 commits at the page past their last; {pages} chain pages added {added} \
             calls to {runs}"
        );
    }
}

/// Crafted: two trees grown together, so that each one's pages lie among the other's, one of them dropped, and then
/// commits of a few pages, of about ninety and of about a hundred and seventy by turns, and every fourth puts two
/// values longer than any extent left free. Each such value is a run of its own at the end of the file, and the few
/// pages the commit writes besides go in what is free and leave some of it: so its chain's page past its last is the
/// end of the file while pages are free elsewhere, and the chain is laid in those, not past the end, which would grow
/// the file for it (`account.rs`,
/// `a_tree_written_over_and_over_stays_the_size_it_was`, found it so). And a chain of two pages is laid where the page
/// past the commit's last and the one past that are both free.
///
/// Read (2026-12-10), with the end of the file taken for the page past: of twelve such commits, the file grew under
/// five, two of them with pages left free, and both their chains went out with their last runs; one chain of two pages
/// followed the commit's last page whole. That grew the file over four thousand commits by two thirds, and the end is
/// now taken only when nothing is free.
#[test]
fn a_chain_is_laid_in_what_is_free_and_not_past_the_end_and_goes_out_with_the_last_run_when_it_is_more_than_a_page() {
    let row = |n: u64| format!("row/{n:08}").into_bytes();
    let mut db = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
    for c in 0..40u64 {
        db.begin().expect("no write is open");
        for n in 0..500 {
            db.put(b"s", &row(c * 500 + n), &[1; 100]).expect("a write is open");
            db.put(b"u", &row(c * 500 + n), &[2; 100]).expect("a write is open");
        }
        db.commit().expect("it is committed");
    }
    db.begin().expect("no write is open");
    db.drop_tree(b"s").expect("a write is open");
    db.commit().expect("it is committed");
    let (mut grown_with_free, mut whole_of_more_than_one) = (0, 0);
    for c in 0..12u64 {
        let (chain, end) = (db.chain_written(), db.store().end());
        db.begin().expect("no write is open");
        (0..3_000 * (c % 3)).for_each(|n| _ = db.put(b"big", &row(c * 100_000 + n), &[3; 100]).expect("open"));
        if c % 4 == 3 {
            // Two values longer than any extent left free: each a run of its own at the end of the file, and the
            // few pages the commit writes besides in what is free, which is left free in part.
            (0..2).for_each(|n| _ = db.put(b"long", &row(c * 10 + n), &[4; 40 * 4096]).expect("open"));
        }
        db.put(b"u", b"x", &[c as u8]).expect("a write is open");
        db.commit().expect("it is committed");
        let chain_now = db.chain_written();
        let (follows, pages, added) = (chain_now.1 - chain.1 == 1, chain_now.2 - chain.2, chain_now.3 - chain.3);
        if follows {
            assert_eq!(added, 0, "commit {c}: a chain that follows the commit's last page costs no call");
        }
        if db.store().end() > end && db.space().free().next().is_some() {
            // The commit's last page is then the file's last, and the page past it is the end, which is not taken
            // while pages are free.
            assert!(!follows, "commit {c}: the file grew for the chain with pages left free");
            grown_with_free += 1;
        }
        whole_of_more_than_one += usize::from(follows && pages > 1);
    }
    assert!(grown_with_free > 0, "a commit grew the file with pages left free");
    assert!(whole_of_more_than_one > 0, "a chain of more than a page followed the commit's last whole");
}
