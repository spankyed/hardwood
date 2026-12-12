//! What a commit stops using is found from what the write noted of each page it loaded to change, and no page is
//! read again for it (W6).
#![cfg(debug_assertions)]

use std::ops::Bound;

use hardwood_kernel::store;
use hardwood_kernel::system::Fault;
use hardwood_kernel::tree::{At, Db, Error};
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
            let ops = |db: &mut Db<Sim>, draw: &mut Draw| {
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

/// The figure written before it was read (W18): a commit that changes leaves held as bytes with no long key and no
/// value held beside them reads no cell to find what of them waits for a place or what rests lie where they lie, and
/// reads each cell once, and no more, to find what values lie elsewhere. Where a value does lie elsewhere it is found.
#[test]
fn a_commit_reads_no_cell_of_a_leaf_with_nothing_beside_it_but_once_for_what_lies_elsewhere() {
    let mut db = Db::create(Sim::new(), 4096, WHICH).expect("it is made");
    let row = |n: u64| format!("row/{n:06}").into_bytes();
    const ROWS: u64 = 4_000;
    db.begin().expect("no write is open");
    for n in 0..ROWS {
        db.put(b"t", &row(n), &[7; 40]).expect("a write is open");
    }
    db.commit().expect("it is committed");
    // Every twentieth row put over: some two hundred leaves changed where they lie, none with anything beside it.
    let (cells, leaves) = (db.cells_read(), db.reached_laid());
    db.begin().expect("no write is open");
    for n in (0..ROWS).step_by(20) {
        db.put(b"t", &row(n), &[8; 40]).expect("a write is open");
    }
    db.commit().expect("it is committed");
    let (read, reached) = (db.cells_read() - cells, db.reached_laid() - leaves);
    assert!(reached >= 40, "{reached} leaves held as bytes reached");
    // Each cell of each leaf reached, once, for what lies elsewhere: no more than there are rows, and nothing for what
    // waits or what rests lie.
    assert!(read > 0 && read <= ROWS, "{read} cells read of {reached} leaves, of {ROWS} rows");
    // A value in pages of its own, and its neighbours changed after: it is found from its cell, and still read.
    db.begin().expect("no write is open");
    db.put(b"t", &row(1_000), &[9; 9_000]).expect("a write is open");
    db.commit().expect("it is committed");
    let cells = db.cells_read();
    db.begin().expect("no write is open");
    for n in 990..1_010 {
        if n != 1_000 {
            db.put(b"t", &row(n), &[6; 40]).expect("a write is open");
        }
    }
    db.commit().expect("it is committed");
    let read = db.cells_read() - cells;
    assert!(read > 0 && read <= 400, "{read} cells read where twenty neighbours of a long value changed");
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

/// How many extents a page of the space's chain says at most: a change says each in sixteen bytes.
const EXTENTS_A_CHAIN_PAGE: u64 = 4096 / 16;

/// What a commit cost of the space and of hashing, and what it wrote.
struct Cost {
    looked: u64,
    /// Of those, the extents made free that commits before it stopped using.
    released: u64,
    /// The extents it put in the queue as it read what was dropped whole.
    walked: u64,
    hashed: u64,
    written: u64,
    chain: u64,
    again: bool,
    /// The extents the space has after the commit, counted unlooked.
    extents: u64,
    /// The rounds of taking the chain's pages, and the pages the first took.
    rounds: (u64, u64),
}

/// Make one commit with `ops`, and say what it cost.
fn costed(db: &mut Db<Sim>, ops: impl FnOnce(&mut Db<Sim>)) -> Cost {
    let (costs, pages, chain) = (db.costs(), db.runs_written().0, db.chain_written().2);
    db.begin().expect("no write is open");
    ops(db);
    db.commit().expect("it is committed");
    let now = db.costs();
    let space = db.space();
    Cost {
        looked: now.extents_looked_at - costs.extents_looked_at,
        released: now.extents_released - costs.extents_released,
        walked: now.extents_walked - costs.extents_walked,
        hashed: now.rows_hashed - costs.rows_hashed,
        written: db.runs_written().0 - pages,
        chain: db.chain_written().2 - chain,
        again: now.chains_begun_again > costs.chains_begun_again,
        // Counted as the kernel's own checks count, without its looking counted.
        extents: space.unlooked(|| space.free().count() + space.queued().count()) as u64,
        rounds: db.chain_rounds(),
    }
}

/// What each round of taking a chain's pages divides the next round's by at least (`chain.rs`, `ROUNDS`): what a page
/// holds of the lists, less what five pages where one list gives way to the next may leave unfilled besides, over the
/// 32 bytes a page taken adds.
fn rounds_base() -> u64 {
    let room = 4096 - hardwood_format::space::LISTS;
    let largest = 8 + hardwood_format::branch::Child::BYTES + 1;
    ((room - 5 * largest) / 32) as u64
}

/// How many times a commit looks at an extent it makes free: once in the queue, twice joining it to what is free
/// beside it, and twice telling it free as the commit says the space (`Space::release`, `join`, `tell_given`).
const LOOKS_A_RELEASE: u64 = 5;

/// The bound every commit is held to. It looks at no more than eight free extents for each page it writes and sixteen
/// more, besides what it makes free that commits before it stopped using: [`LOOKS_A_RELEASE`] looks for each such
/// extent. What a commit queues is paid for by a later one, and over a run by the pages written and what was dropped
/// (the thousand commits). One that begins the space's chain again finds the space whole in each round of taking the chain's pages,
/// and writes all of it: so it looks besides at no more extents, each round, than the chain pages it writes say,
/// which a page's size bounds. Rounds are bounded too, by what the first round took (`chain.rs`, `ROUNDS`): no more
/// than `3 + ⌈log_b p⌉` for `p` pages, `b` being [`rounds_base`].
///
/// Written first as `2 + ⌈log₁₂₈ p⌉` (2026-12-11), with slack said to end the rounds at once: commit 569 of the thousand
/// took three rounds, its first taking one page. What a round leaves unfilled may be anything short of a page, so the
/// round after one that takes a page may take one more; and entries added at the head of the lists change what the
/// pages where one list gives way to the next leave unfilled.
fn held(cost: &Cost, at: &str) {
    let (rounds, first) = cost.rounds;
    let base = rounds_base();
    let log = (0..).find(|e| base.pow(*e) >= first.max(1)).expect("a power of the base is past it");
    assert!(rounds <= 3 + u64::from(log), "{at}: {rounds} rounds, the first taking {first} pages");
    let whole = if cost.again {
        assert!(
            cost.extents <= EXTENTS_A_CHAIN_PAGE * cost.chain,
            "{at}: {} extents said in {} chain pages",
            cost.extents,
            cost.chain
        );
        rounds * EXTENTS_A_CHAIN_PAGE * cost.chain
    } else {
        0
    };
    assert!(
        cost.looked <= 8 * cost.written + 16 + LOOKS_A_RELEASE * cost.released + whole,
        "{at}: {} extents looked at, {} of them made free, {} pages written, {} of them the chain's, begun again {}",
        cost.looked,
        cost.released,
        cost.written,
        cost.chain,
        cost.again
    );
    assert!(cost.hashed <= 128 * cost.written, "{at}: {} rows hashed, {} pages written", cost.hashed, cost.written);
}

/// The figures written before they were read (W6, for `cost.run-by-what-it-changed`): a commit of `k` rows put new,
/// `k` put over and `k` deleted is held to [`held`], and hashes no more than 128 rows for each page it writes,
/// whatever the file's rows and however broken up what is free: on files of a thousand, ten thousand and a hundred
/// thousand rows, with what is free in few extents and in many.
///
/// Written before the first reading, and wrong (2026-12-11): fewer than six of the eighteen commits would begin the
/// chain again, and such a commit would look at every extent once more, read apart from the bound. Nine began again,
/// since a commit of a hundred rows writes several pages of the chain's change and the whole of a space this small is
/// a page or two; and such a commit looks at every extent once in each round of taking the chain's pages, two in those
/// runs. The bound in [`held`] was written after, from the chain's rule, and is the figure for every reading since.
#[test]
fn what_a_commit_looks_at_of_the_space_and_hashes_is_bounded_by_the_pages_it_writes() {
    let row = |n: u64| format!("row/{n:08}").into_bytes();
    let mut again_at = 0;
    for rows in [1_000u64, 10_000, 100_000] {
        for many in [false, true] {
            let mut db = shaped(rows, many);
            for k in [1u64, 10, 100] {
                let cost = costed(&mut db, |db| {
                    for n in 0..k {
                        db.put(b"t", &row(rows + n), &[1; 100]).expect("a write is open");
                        db.put(b"t", &row(n * (rows / k / 2).max(1)), &[2; 100]).expect("a write is open");
                        db.delete(b"t", &row(rows / 2 + n * (rows / k / 2).max(1))).expect("a write is open");
                    }
                });
                eprintln!(
                    "costs: {rows} rows, {} free, k {k}: {} pages written, {} extents looked at, {} rows hashed{}",
                    if many { "many" } else { "few" },
                    cost.written,
                    cost.looked,
                    cost.hashed,
                    if cost.again {
                        format!(", the chain begun again in {} pages over {} extents", cost.chain, cost.extents)
                    } else {
                        String::new()
                    }
                );
                again_at += u64::from(cost.again);
                held(&cost, &format!("{rows} rows, many {many}, k {k}"));
            }
        }
    }
    assert!(again_at > 0, "no commit began the chain again");
}

/// A thousand commits of ten rows put new, ten put over and ten deleted, on a hundred thousand rows with what is free
/// in many extents: whether what a chain begun again costs is paid for, over a run, by the pages the commits write.
/// Every hundred commits, one puts a table of a thousand, five thousand or twenty thousand rows beside, and a later
/// one drops it; and between, one deletes a range of two thousand rows: what is dropped whole is read a page at a
/// time over the commits after, and made free with no page written for it.
///
/// Written before it was read (2026-12-11): every commit is held to [`held`]. The chain begins again no more often
/// than the pages of change it wrote in all over the least whole a beginning wrote, and once more; so the pages its
/// beginnings wrote in all are no more than the pages of change and the largest whole once. And over the run, the
/// extents looked at are no more than eight for each page written, sixteen for each commit, what was made free, and
/// three times the extents the space had at each beginning; and what was made free is no more than two extents for
/// each page written, since a commit stops using the page each it writes was, and two for each it joins, besides each
/// extent read of what was dropped whole and the whole of the chain the run began with. (Written before the drops were
/// drawn, as two for each page written alone: the reviewer saw that it fails once a run drops a table.)
///
/// Its first reading (2026-12-11) found commit 99 looking at 331 extents for 39 pages written, past `8·39 + 16`, which
/// had held over the eighteen commits of the test before: a commit makes free what the commits before it stopped
/// using, and the bound per commit had not counted it. It is counted apart now, and bounded over the run.
/// Counted first as one look for each extent made free, which held while what was made free was little beside what
/// was written; with drops drawn, commit 41, after a range of two thousand rows was deleted, made 100 extents free and
/// looked at 506 for 42 pages written. Making an extent free looks at it five times, and the bound says so.
#[test]
fn over_a_thousand_commits_what_beginning_the_chain_again_costs_is_paid_for_by_the_pages_written() {
    let row = |n: u64| format!("row/{n:08}").into_bytes();
    let rows = 100_000u64;
    let mut db = shaped(rows, true);
    let mut draw = Draw(7);
    let (mut looked, mut written, mut changes, mut beginnings, mut least, mut at_beginnings) =
        (0u64, 0u64, 0u64, 0u64, u64::MAX, 0u64);
    let (mut wholes, mut largest, mut released) = (0u64, 0u64, 0u64);
    let commits = 1_000u64;
    let (mut walked, mut dropped) = (0u64, 0u64);
    for commit in 0..commits {
        let cost = costed(&mut db, |db| {
            match commit % 100 {
                20 => {
                    for n in 0..[1_000u64, 5_000, 20_000][(commit / 100 % 3) as usize] {
                        db.put(b"d", &row(n), &[3; 100]).expect("a write is open");
                    }
                }
                40 => {
                    let from = draw.below(rows);
                    let range = (Bound::Included(row(from)), Bound::Excluded(row(from + 2_000)));
                    db.delete_range(b"t", &range).expect("a write is open");
                }
                60 => {
                    dropped += u64::from(db.drop_tree(b"d").expect("a write is open"));
                }
                _ => {}
            }
            for n in 0..10 {
                db.put(b"t", &row(rows + commit * 10 + n), &[1; 100]).expect("a write is open");
                db.put(b"t", &row(draw.below(rows)), &[2; 100]).expect("a write is open");
                db.delete(b"t", &row(draw.below(rows))).expect("a write is open");
            }
        });
        held(&cost, &format!("commit {commit}"));
        looked += cost.looked;
        written += cost.written;
        released += cost.released;
        walked += cost.walked;
        if cost.again {
            beginnings += 1;
            least = least.min(cost.chain);
            largest = largest.max(cost.chain);
            wholes += cost.chain;
            at_beginnings += cost.extents;
        } else {
            changes += cost.chain;
        }
    }
    eprintln!(
        "a thousand commits: {beginnings} began the chain again, {wholes} pages in all, the least whole {least} and \
         the largest {largest}; {changes} pages of change; {looked} extents looked at, {written} pages written, \
         {at_beginnings} extents at the beginnings, {released} made free, {walked} read of {dropped} tables dropped"
    );
    assert!(dropped == 10 && walked > 0, "{dropped} tables dropped, {walked} extents read of them");
    assert!(
        released <= 2 * written + walked + largest,
        "{released} extents made free, {written} pages written, {walked} read of what was dropped, the largest whole \
         {largest}"
    );
    assert!(beginnings > 0, "no commit began the chain again");
    assert!(
        beginnings <= changes / least + 1,
        "{beginnings} beginnings, {changes} pages of change, the least whole {least}"
    );
    assert!(
        wholes <= changes + largest,
        "{wholes} pages of the chain whole, {changes} of change, the largest whole {largest}"
    );
    assert!(
        looked <= 8 * written + 16 * commits + LOOKS_A_RELEASE * released + 3 * at_beginnings,
        "{looked} extents looked at, {written} pages written, {at_beginnings} extents at the beginnings"
    );
}

/// The figure written before it was read (W19): a leaf loaded to be changed where it lies is walked once where a read
/// has held its structure already, the look that it is laid collecting what of it lies elsewhere; and twice where no
/// read has, the second holding it to what a read would. What is put is read back.
#[test]
fn a_leaf_read_and_then_changed_is_walked_once_to_be_loaded() {
    let mut db = Db::create(Sim::new(), 4096, WHICH).expect("it is made");
    let row = |n: u64| format!("row/{n:06}").into_bytes();
    const ROWS: u64 = 4_000;
    db.begin().expect("no write is open");
    for n in 0..ROWS {
        db.put(b"t", &row(n), &[7; 40]).expect("a write is open");
    }
    db.put(b"t", &row(2_001), &[9; 9_000]).expect("a write is open");
    db.commit().expect("it is committed");
    // Read and then put, as an index is: every leaf's structure is held by the read before the put loads it.
    let was = db.leaf_walks();
    db.begin().expect("no write is open");
    for n in (0..ROWS).step_by(20) {
        assert!(db.get(At::Writing, b"t", &row(n)).expect("it is read").is_some());
        db.put(b"t", &row(n), &[8; 40]).expect("a write is open");
    }
    db.commit().expect("it is committed");
    let (loaded, walks) = (db.leaf_walks().0 - was.0, db.leaf_walks().1 - was.1);
    assert!(loaded >= 40, "{loaded} leaves loaded");
    assert_eq!(walks, loaded, "{walks} walks of {loaded} leaves read and then loaded");
    // Put with no read before, into leaves this store laid: the structure of what it laid is held as it is read back
    // (W26), so the load walks each once all the same.
    let was = db.leaf_walks();
    db.begin().expect("no write is open");
    for n in (5..ROWS).step_by(20) {
        db.put(b"t", &row(n), &[5; 40]).expect("a write is open");
    }
    db.commit().expect("it is committed");
    let (loaded, walks) = (db.leaf_walks().0 - was.0, db.leaf_walks().1 - was.1);
    assert!(loaded >= 40, "{loaded} leaves loaded");
    assert_eq!(walks, loaded, "{walks} walks of {loaded} leaves the store laid, loaded unread");
    // Put with no read before, by a store that laid none of them, as one that opens the file: the load holds the
    // leaf to what a read would, a second walk.
    db.store().forget();
    let was = db.leaf_walks();
    db.begin().expect("no write is open");
    for n in (10..ROWS).step_by(20) {
        db.put(b"t", &row(n), &[6; 40]).expect("a write is open");
    }
    db.commit().expect("it is committed");
    let (loaded, walks) = (db.leaf_walks().0 - was.0, db.leaf_walks().1 - was.1);
    assert!(loaded >= 40 && walks > loaded && walks <= 2 * loaded, "{walks} walks of {loaded} leaves loaded unread");
    db.begin().expect("no write is open");
    assert_eq!(db.get(At::Writing, b"t", &row(2_001)).expect("it is read"), Some(vec![9; 9_000]));
    assert_eq!(db.get(At::Writing, b"t", &row(1_990)).expect("it is read"), Some(vec![6; 40]));
    assert_eq!(db.get(At::Writing, b"t", &row(1_980)).expect("it is read"), Some(vec![8; 40]));
}
