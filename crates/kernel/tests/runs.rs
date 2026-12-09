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

/// Commits that put, put over and delete, some with values that lie in pages of their own and some with a write that
/// spills before it commits: the file's bytes at the end, and how many writes it was asked.
fn drive(by_page: bool) -> (Vec<u8>, usize) {
    let mut db = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
    db.write_by_page(by_page);
    let mut draw = Draw(3);
    let row = |n: u64| format!("row/{n:06}").into_bytes();
    for commit in 0..80u64 {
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
    let file = db.store().file();
    (file.bytes().to_vec(), file.asked(Call::Write).0)
}

#[test]
fn pages_written_a_run_at_a_time_are_the_bytes_written_a_page_at_a_time_in_fewer_calls() {
    let (runs, by_runs) = drive(false);
    let (pages, by_pages) = drive(true);
    assert!(runs == pages, "the files differ");
    assert!(by_runs * 2 < by_pages, "{by_runs} writes by runs, {by_pages} by pages");
    eprintln!("runs: {by_runs} writes by runs, {by_pages} by pages, of a file of {} pages", runs.len() / 4096);
}
