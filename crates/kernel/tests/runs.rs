//! A commit's pages are written a run at a time, one call for each run of them one after another in the file: the
//! file comes to the bytes it came to when they were written a page at a time, in fewer calls.
#![cfg(debug_assertions)]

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

/// The figure expected before it was read: a commit's pages are placed one after another from the smallest free
/// extent that holds them all, so most commits' pages are one run or a few, and over the drive a run is at least
/// eight pages long.
const PAGES_A_RUN_AT_LEAST: u64 = 8;

/// One commit's work: puts, puts over and deletes, some with values that lie in pages of their own, and some with a
/// write that spills before it commits.
fn work(db: &mut Db<Sim>, draw: &mut Draw, commit: u64) {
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
    let (writes, pages, runs) = asked(&by_runs);
    eprintln!("runs: {pages} pages in {runs} runs, {} a run; {writes} writes, {} by pages", pages / runs, asked(&by_pages).0);
    assert!(pages >= PAGES_A_RUN_AT_LEAST * runs, "{pages} pages in {runs} runs");
}
