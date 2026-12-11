//! What a commit stops using is found from what the write noted of each page it loaded to change, and no page is
//! read again for it (W6).
#![cfg(debug_assertions)]

use hardwood_kernel::store;
use hardwood_kernel::system::Fault;
use hardwood_kernel::tree::{Db, Error};
use hardwood_sim::{Refusing, Sim};

const WHICH: [u8; 16] = *b"a database's own";

/// How many times a call the system refuses is asked again before the check gives up on it.
const TRIES: u32 = 100;

/// A draw of numbers from a seed.
struct Draw(u64);

impl Draw {
    fn below(&mut self, below: u64) -> u64 {
        self.0 = self.0.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
        (self.0 >> 33) % below
    }
}

fn refused(error: &Error) -> bool {
    matches!(error, Error::Store(store::Error::System(Fault::Io(_) | Fault::Full)))
}

/// The figure written before it was read (W6): at every commit, finding what it stops using reads no page again for
/// what the page names but those the write loaded to change and noted, which a build with checks reads to hold the
/// note to the page. So the second of [`Db::left_read`] does not move, whatever the commit did: puts, puts over and
/// deletes, values in pages of their own, a write that spills what it has in memory every few operations, a mark set
/// and rolled back, and a commit the system refused, committed again with what the write noted the first time.
#[test]
fn a_commit_finds_what_it_stops_using_from_what_its_write_noted_and_reads_no_page_again_for_it() {
    let (mut noted, mut refusals, mut rolled_back) = (0, 0, 0);
    for seed in 1..=6u64 {
        let refusing = Refusing { seed, write: 40, ..Refusing::default() };
        let made = (0..TRIES).find_map(|_| match Db::create(Sim::refusing(refusing), 4096, WHICH) {
            Ok(db) => Some(db),
            Err(error) if refused(&error) => None,
            Err(other) => panic!("seed {seed}: {other:?}"),
        });
        let mut db = made.expect("made within the tries");
        if seed % 2 == 0 {
            db.set_bound(16);
        }
        let mut draw = Draw(seed);
        let row = |n: u64| format!("row/{n:06}").into_bytes();
        for commit in 0..60u64 {
            db.begin().expect("no write is open");
            let mut ops = |db: &mut Db<Sim>, draw: &mut Draw| {
                let base = draw.below(20_000);
                for n in 0..draw.below(400) {
                    let len = if draw.below(25) == 0 { 3_000 + draw.below(9_000) } else { 40 + draw.below(200) };
                    db.put(b"t", &row(base + n), &vec![commit as u8; len as usize]).expect("a write is open");
                }
                for _ in 0..draw.below(100) {
                    db.delete(b"t", &row(draw.below(20_000))).expect("a write is open");
                }
            };
            ops(&mut db, &mut draw);
            if draw.below(4) == 0 {
                let mark = db.savepoint().expect("a write is open");
                ops(&mut db, &mut draw);
                db.rollback(mark).expect("it is rolled back");
                rolled_back += 1;
            }
            let before = db.left_read();
            let committed = (0..TRIES).any(|_| match db.commit() {
                Ok(_) => true,
                Err(error) if refused(&error) => {
                    refusals += 1;
                    false
                }
                Err(other) => panic!("seed {seed}, commit {commit}: {other:?}"),
            });
            assert!(committed, "seed {seed}, commit {commit}: refused {TRIES} times running");
            let after = db.left_read();
            assert_eq!(
                after.1, before.1,
                "seed {seed}, commit {commit}: a page read again that the write did not note"
            );
            noted += after.0 - before.0;
        }
    }
    eprintln!("left: {noted} pages noted and found from the note, {refusals} commits refused, {rolled_back} marks");
    assert!(noted > 0 && refusals > 0 && rolled_back > 0, "{noted} noted, {refusals} refused, {rolled_back} marks");
}
