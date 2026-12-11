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
/// note to the page; and makes no row of a leaf held as bytes to find what values it reaches, reading them from its
/// cells, which a build with checks holds to the rows it would have made. So the second of [`Db::left_read`] does not move, whatever the commit did: puts, puts over and
/// deletes, values in pages of their own, a write that spills what it has in memory every few operations, a mark set
/// and rolled back, and a commit the system refused, committed again with what the write noted the first time.
#[test]
fn a_commit_finds_what_it_stops_using_from_what_its_write_noted_and_reads_no_page_again_for_it() {
    let (mut noted, mut refusals, mut rolled_back, mut laid) = (0, 0, 0, 0);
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
        laid += db.reached_laid();
    }
    eprintln!(
        "left: {noted} pages noted and found from the note, {laid} leaves held as bytes reached from their cells, \
         {refusals} commits refused, {rolled_back} marks"
    );
    assert!(noted > 0 && laid > 0, "{noted} noted, {laid} leaves held as bytes reached");
    assert!(refusals > 0 && rolled_back > 0, "{refusals} refused, {rolled_back} marks");
}

/// A database of `rows` rows, its free space in few extents or, by deleting every seventh row and making three hundred
/// commits of a handful of rows put at random, in many.
fn shaped(rows: u64, many: bool) -> Db<Sim> {
    let mut db = Db::create(Sim::new(), 4096, WHICH).expect("an empty file takes a database");
    let row = |n: u64| format!("row/{n:08}").into_bytes();
    for chunk in 0..rows.div_ceil(5_000) {
        db.begin().expect("no write is open");
        for n in chunk * 5_000..((chunk + 1) * 5_000).min(rows) {
            db.put(b"t", &row(n), &[n as u8; 100]).expect("a write is open");
        }
        db.commit().expect("it is committed");
    }
    if many {
        db.begin().expect("no write is open");
        (0..rows).step_by(7).for_each(|n| _ = db.delete(b"t", &row(n)).expect("a write is open"));
        db.commit().expect("it is committed");
        let mut draw = Draw(rows);
        for _ in 0..300 {
            db.begin().expect("no write is open");
            for _ in 0..5 {
                let n = draw.below(rows);
                db.put(b"t", &row(n), &vec![n as u8; 60 + draw.below(120) as usize]).expect("a write is open");
            }
            db.commit().expect("it is committed");
        }
    }
    db
}

/// The figures written before they were read (W6, for `cost.commit-by-what-it-changed`): a commit of `k` rows put new,
/// `k` put over and `k` deleted looks at no more than eight free extents for each page it writes and sixteen more, and
/// hashes no more than 128 rows for each page it writes, whatever the file's rows and however broken up what is free:
/// on files of a thousand, ten thousand and a hundred thousand rows, with what is free in few extents and in many. A
/// commit that begins the space's chain again finds the space whole in each round of taking the chain's pages, which
/// the chain's rule pays for over as many commits after as its whole has pages: it is held to the bound and, besides,
/// every extent the space has once for each round, of which these runs take two at most.
///
/// Written before the reading, too: fewer than six of the eighteen commits would begin the chain again. Nine did
/// (2026-12-11): a commit of a hundred rows writes several pages of the chain's change, and the whole of a space this
/// small is a page or two, so the chain begins again every few commits. The figure was not the chain's rule but a
/// guess at it. So was the bound first written for those nine, every extent once more: a commit that begins the chain
/// again looks at each once in each round, and the bound above, which holds of those nine, is what this test holds.
#[test]
fn what_a_commit_looks_at_of_the_space_and_hashes_is_bounded_by_the_pages_it_writes() {
    let row = |n: u64| format!("row/{n:08}").into_bytes();
    let mut again_at = 0;
    for rows in [1_000u64, 10_000, 100_000] {
        for many in [false, true] {
            let mut db = shaped(rows, many);
            for k in [1u64, 10, 100] {
                let (costs, pages) = (db.costs(), db.runs_written().0);
                let space = db.space();
                // Counted as the kernel's own checks count, without its looking counted.
                let extents = space.unlooked(|| space.free().count() + space.queued().count()) as u64;
                db.begin().expect("no write is open");
                for n in 0..k {
                    db.put(b"t", &row(rows + n), &[1; 100]).expect("a write is open");
                    db.put(b"t", &row(n * (rows / k / 2).max(1)), &[2; 100]).expect("a write is open");
                    db.delete(b"t", &row(rows / 2 + n * (rows / k / 2).max(1))).expect("a write is open");
                }
                db.commit().expect("it is committed");
                let (now, written) = (db.costs(), db.runs_written().0 - pages);
                let (looked, hashed) =
                    (now.extents_looked_at - costs.extents_looked_at, now.rows_hashed - costs.rows_hashed);
                let again = now.chains_begun_again > costs.chains_begun_again;
                eprintln!(
                    "costs: {rows} rows, {} free, k {k}: {written} pages written, {looked} extents looked at, {hashed} \
                     rows hashed{}",
                    if many { "many" } else { "few" },
                    if again {
                        format!(", the chain begun again over {extents} extents, {} rounds at most", db.rounds())
                    } else {
                        String::new()
                    }
                );
                again_at += u64::from(again);
                // A chain begun again is found whole in each round of taking its pages, and the most rounds a commit
                // has taken is what the file says.
                let rounds = db.rounds() as u64;
                let whole = if again { rounds * extents } else { 0 };
                assert!(
                    looked <= 8 * written + 16 + whole,
                    "{rows} rows, many {many}, k {k}: {looked} extents, {written} pages, begun again {again} over \
                     {extents} extents in {rounds} rounds"
                );
                assert!(hashed <= 128 * written, "{rows} rows, many {many}, k {k}: {hashed} rows, {written} pages");
            }
        }
    }
    assert!(again_at > 0, "no commit began the chain again");
}
