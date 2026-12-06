//! The vacuum (`docs/design.md`, Giving space back): a step moves what a commit keeps at or past its ceiling into free
//! pages below it, by copy-on-write, and what every tree holds reads as it did. Once what the step stopped using is free,
//! nothing at or past the ceiling is kept, and a cut gives it back.

use std::collections::BTreeMap;
use std::ops::Bound;

use hardwood_format::seq::Seq;
use hardwood_kernel::commit::{GIVES_BACK, Hold};
use hardwood_kernel::journal::LEAST;
use hardwood_kernel::system::{File, System};
use hardwood_kernel::tracked::Ranges;
use hardwood_kernel::tree::{At, Db, Error, MOVES, TAIL_STEPS};
use hardwood_sim::Sim;
use hardwood_sim::machine::{Machine, Name, Process};

const WHICH: [u8; 16] = *b"a database's own";
const PAGE: u64 = 4096;
const ALL: (Bound<Vec<u8>>, Bound<Vec<u8>>) = (Bound::Unbounded, Bound::Unbounded);

type Trees = BTreeMap<Vec<u8>, Vec<(Vec<u8>, Vec<u8>)>>;

fn made() -> Db<Sim> {
    Db::create(Sim::new(), PAGE as u32, WHICH).expect("an empty file takes a database")
}

fn committed<F: File>(db: &mut Db<F>, write: impl FnOnce(&mut Db<F>)) {
    db.begin().expect("no write is open");
    write(db);
    db.commit().expect("it is committed");
}

/// `rows` rows of 1800 bytes of `with` in `tree`, two to a leaf.
fn rows<F: File>(db: &mut Db<F>, tree: &[u8], rows: u32, with: u8) {
    committed(db, |db| {
        for key in 0..rows {
            db.put(tree, &key.to_be_bytes(), &[with; 1800]).expect("it is put");
        }
    });
}

/// Drop `tree`, and commit twice: what it held is free, nothing holding the commits before.
fn dropped<F: File>(db: &mut Db<F>, tree: &[u8]) {
    committed(db, |db| assert_eq!(db.drop_tree(tree), Ok(true)));
    committed(db, |_| {});
    committed(db, |_| {});
}

/// Every tree, as the newest commit reads it.
fn read(db: &mut Db<Sim>) -> Trees {
    let names = db.trees(At::Newest).expect("it is read");
    names
        .into_iter()
        .map(|name| (name.clone(), db.scan(At::Newest, &name, &ALL, false, usize::MAX).expect("read")))
        .collect()
}

/// Take a step of the vacuum and commit it, and say how many pages it moved.
fn step(db: &mut Db<Sim>) -> u64 {
    db.begin().expect("no write is open");
    let moved = db.vacuum().expect("it is read");
    db.commit().expect("it is committed");
    moved
}

/// Pages at or past `ceiling` that are neither free nor waiting: what the newest commit keeps there.
fn kept_past<F: File>(db: &Db<F>, ceiling: u64) -> Vec<u64> {
    let end = db.store().end();
    let gone = |page: u64| {
        let within = |(first, pages): (u64, u64)| (first..first + pages).contains(&page);
        db.space().free().any(within) || db.space().queued().any(|(_, run)| within(run))
    };
    (ceiling..end).filter(|page| !gone(*page)).collect()
}

/// A database with rows low in the file, a large tree after them, and `tail` written after that: the large tree then
/// dropped, so that a hole lies between the rows and the tail.
fn with_a_hole(tail: impl FnOnce(&mut Db<Sim>)) -> Db<Sim> {
    let mut db = made();
    rows(&mut db, b"low", 200, 0x10);
    rows(&mut db, b"hole", 1400, 0x20);
    tail(&mut db);
    dropped(&mut db, b"hole");
    db
}

/// Rows written past a hole are moved into it: once what the step stopped using is free, nothing is kept at or past the
/// ceiling, and every tree reads as it did.
#[test]
fn rows_past_a_hole_are_moved_into_it_and_read_as_they_did() {
    let mut db = with_a_hole(|db| rows(db, b"tail", 200, 0x30));
    let before = read(&mut db);
    let ceiling = db.ceiling().expect("a step is to be taken");
    assert!(!kept_past(&db, ceiling).is_empty());
    let moved = step(&mut db);
    assert!((100..=MOVES).contains(&moved), "{moved}");
    assert_eq!(kept_past(&db, ceiling), Vec::<u64>::new());
    assert_eq!(read(&mut db), before);
    // What it stopped using comes free, and the file's tail with it.
    committed(&mut db, |_| {});
    committed(&mut db, |_| {});
    let end = db.store().end();
    assert_eq!(db.space().free().last().map(|(first, pages)| first + pages), Some(end));
    assert!(db.space().free().last().is_some_and(|(first, _)| first <= ceiling));
}

/// A value in pages of its own, longer than a step moves, that lies across the ceiling is moved whole in one step.
#[test]
fn a_value_longer_than_a_step_that_lies_across_the_ceiling_is_moved_whole() {
    let value: Vec<u8> = (0..MOVES as usize * 3 / 2 * PAGE as usize).map(|at| at as u8).collect();
    let mut db = made();
    db.set_moves(64);
    rows(&mut db, b"low", 200, 0x10);
    rows(&mut db, b"hole", 1400, 0x20);
    committed(&mut db, |db| assert_eq!(db.put(b"value", b"v", &value), Ok(false)));
    rows(&mut db, b"tail", 40, 0x30);
    dropped(&mut db, b"hole");
    let before = read(&mut db);
    let ceiling = db.ceiling().expect("a step is to be taken");
    let moved = step(&mut db);
    assert!(moved > MOVES, "{moved}");
    assert_eq!(kept_past(&db, ceiling), Vec::<u64>::new());
    assert_eq!(read(&mut db), before);
}

/// A value appended to over many commits, with runs below a hole and past it.
fn grown_across_a_hole() -> Db<Sim> {
    let run = |nth: u8| vec![nth; 20 * PAGE as usize];
    let mut db = made();
    db.set_moves(64);
    rows(&mut db, b"low", 400, 0x10);
    for nth in 0..6 {
        committed(&mut db, |db| assert!(db.append(b"grown", b"g", &run(nth)).is_ok()));
    }
    rows(&mut db, b"hole", 1400, 0x20);
    for nth in 6..8 {
        committed(&mut db, |db| assert!(db.append(b"grown", b"g", &run(nth)).is_ok()));
    }
    dropped(&mut db, b"hole");
    db
}

/// A step whose commit finds no room below its ceiling, here for a run of the value that lies across it and is moved
/// whole, is followed by one whose ceiling is past that run; and once the file's end moves, by one as low as any.
#[test]
fn a_step_that_finds_no_room_is_followed_by_one_past_what_lay_across_its_ceiling() {
    let mut db = grown_across_a_hole();
    let ceiling = db.ceiling().expect("a step is to be taken");
    db.begin().expect("no write is open");
    assert!(db.vacuum().expect("it is read") > 0);
    assert!(matches!(db.commit(), Err(Error::NoRoom { .. })));
    db.abort().expect("a write is open");
    // The run ends where the hole begins.
    let next = db.ceiling().expect("a step is to be taken");
    assert!(next > ceiling && db.space().free().any(|(first, _)| first == next), "{ceiling}, then {next}");
    // The file grows past where it ended, with a value too long for the hole, which is then deleted: the free pages
    // that end the file change no ceiling, and it is where it was found before.
    let end = db.store().end();
    let value = vec![1; 1400 * PAGE as usize];
    committed(&mut db, |db| assert_eq!(db.put(b"value", b"v", &value), Ok(false)));
    assert!(db.store().end() > end);
    committed(&mut db, |db| assert_eq!(db.delete(b"value", b"v"), Ok(true)));
    committed(&mut db, |_| {});
    committed(&mut db, |_| {});
    assert_eq!(db.ceiling(), Some(ceiling));
}

/// A step whose commit finds no room below its ceiling for a value in pages of its own that lies across it, longer than
/// the hole, is followed by one whose ceiling is past that value, and that one is made: what lies after the value is
/// moved into the hole.
#[test]
fn a_step_that_finds_no_room_for_a_value_across_its_ceiling_is_followed_by_one_past_it_that_is_made() {
    let mut db = made();
    db.set_moves(64);
    rows(&mut db, b"low", 200, 0x10);
    rows(&mut db, b"hole", 1400, 0x20);
    let value = vec![0x40; 2000 * PAGE as usize];
    committed(&mut db, |db| assert_eq!(db.put(b"value", b"v", &value), Ok(false)));
    rows(&mut db, b"tail", 40, 0x30);
    // Free pages end the file, so that a step past the value leaves enough to cut.
    rows(&mut db, b"end", 400, 0x50);
    dropped(&mut db, b"end");
    dropped(&mut db, b"hole");
    let before = read(&mut db);
    let ceiling = db.ceiling().expect("a step is to be taken");
    db.begin().expect("no write is open");
    assert!(db.vacuum().expect("it is read") > 2000, "the value is moved whole");
    assert!(matches!(db.commit(), Err(Error::NoRoom { .. })));
    db.abort().expect("a write is open");
    // Past the value: all that lies after it, more than half a step, and not half as many as before.
    let next = db.ceiling().expect("a step is to be taken");
    assert!(next > ceiling && used_past(&db, next) > 64 / 2, "{ceiling}, then {next}: {}", used_past(&db, next));
    assert!(step(&mut db) > 0);
    assert_eq!(kept_past(&db, next), Vec::<u64>::new());
    assert_eq!(read(&mut db), before);
}

/// A value appended to over many commits has a head that lists its runs: those that lie below the ceiling stay where
/// they are, and those past it are moved, with the head.
#[test]
fn a_value_with_a_head_keeps_its_runs_below_the_ceiling_and_moves_the_rest() {
    let mut db = grown_across_a_hole();
    let before = read(&mut db);
    // Steps that find no room first, each smaller, as a checkpoint takes them.
    let mut tries = 0;
    let (ceiling, moved) = loop {
        tries += 1;
        assert!(tries < 8, "steps that find no room end");
        let ceiling = db.ceiling().expect("a step is to be taken");
        db.begin().expect("no write is open");
        let moved = db.vacuum().expect("it is read");
        match db.commit() {
            Ok(_) => break (ceiling, moved),
            Err(Error::NoRoom { .. }) => db.abort().expect("a write is open"),
            Err(other) => panic!("{other:?}"),
        }
    };
    // The runs past the ceiling and the head, and not those below it.
    assert!(moved > 0 && moved < 8 * 20, "{moved}");
    assert_eq!(kept_past(&db, ceiling), Vec::<u64>::new());
    assert_eq!(read(&mut db), before);
}

/// The catalog's pages are moved as a tree's are: of trees named after the hole, and of the catalog itself.
#[test]
fn the_catalog_s_pages_past_the_ceiling_are_moved() {
    let mut db = with_a_hole(|db| {
        committed(db, |db| {
            (0..2000_u32).for_each(|name| assert_eq!(db.put(&name.to_be_bytes(), b"k", b"v"), Ok(false)))
        });
    });
    let before = read(&mut db);
    let ceiling = db.ceiling().expect("a step is to be taken");
    assert!(step(&mut db) > 0);
    assert_eq!(kept_past(&db, ceiling), Vec::<u64>::new());
    assert_eq!(read(&mut db), before);
}

/// A step whose write spills as it reads puts what it spills below the ceiling too.
#[test]
fn a_step_that_spills_spills_below_the_ceiling() {
    let mut db = with_a_hole(|db| rows(db, b"tail", 200, 0x30));
    db.set_bound(4);
    let before = read(&mut db);
    let ceiling = db.ceiling().expect("a step is to be taken");
    db.begin().expect("no write is open");
    assert!(db.vacuum().expect("it is read") > 0);
    assert!(!db.spilled_pages().is_empty(), "it spilled");
    assert!(db.spilled_pages().iter().all(|page| *page < ceiling), "{:?}", db.spilled_pages());
    db.commit().expect("it is committed");
    assert_eq!(kept_past(&db, ceiling), Vec::<u64>::new());
    assert_eq!(read(&mut db), before);
}

/// A step whose write spills a value that what is free below the ceiling does not hold in one run is not made, though
/// a run past the ceiling would hold it: what a step spills is below its ceiling or nowhere.
#[test]
fn a_step_whose_spill_finds_no_room_below_the_ceiling_is_not_made() {
    let mut db = made();
    db.set_moves(64);
    // Values of ten pages, each with one of a page after it: dropped, they leave holes of ten pages.
    for nth in 0..200_u32 {
        committed(&mut db, |db| {
            assert_eq!(db.put(b"tens", &nth.to_be_bytes(), &vec![1; 10 * PAGE as usize]), Ok(false));
            assert_eq!(db.put(b"ones", &nth.to_be_bytes(), &vec![2; PAGE as usize]), Ok(false));
        });
    }
    committed(&mut db, |db| assert_eq!(db.put(b"long", b"v", &vec![3; 30 * PAGE as usize]), Ok(false)));
    rows(&mut db, b"end", 200, 0x50);
    dropped(&mut db, b"tens");
    dropped(&mut db, b"end");
    let before = read(&mut db);
    let ceiling = db.ceiling().expect("a step is to be taken");
    assert!(db.space().free().any(|(first, pages)| first >= ceiling && pages >= 30), "a run past it would hold it");
    db.set_bound(1);
    db.begin().expect("no write is open");
    let made = db.vacuum().and_then(|_| db.commit().map(|_| ()));
    assert!(matches!(made, Err(Error::NoRoom { .. })), "{made:?}");
    db.abort().expect("a write is open");
    assert_eq!(read(&mut db), before);
}

/// What a held commit reads, the step leaves as it was: it moves what the newest commit keeps, and what it stops using
/// waits for the hold.
#[test]
fn what_a_held_commit_reads_is_as_it_was_after_a_step() {
    let mut db = with_a_hole(|db| rows(db, b"tail", 200, 0x30));
    let handle = db.hold();
    let before = read(&mut db);
    assert!(step(&mut db) > 0);
    for _ in 0..3 {
        committed(&mut db, |db| assert!(db.put(b"low", b"more", &[1; 3000]).is_ok()));
    }
    let tail = db.scan(At::Held(handle), b"tail", &ALL, false, usize::MAX).expect("it is read");
    assert_eq!(tail, before[&b"tail".to_vec()]);
    db.let_go(handle).expect("it is held");
}

/// No step where too little is free below: rows past a hole no more than as long as they are.
#[test]
fn no_step_is_taken_where_too_little_is_free_below() {
    let mut db = made();
    rows(&mut db, b"low", 200, 0x10);
    rows(&mut db, b"hole", 200, 0x20);
    rows(&mut db, b"tail", 300, 0x30);
    dropped(&mut db, b"hole");
    assert_eq!(db.ceiling(), None);
    db.begin().expect("no write is open");
    assert_eq!(db.vacuum(), Ok(0));
    db.abort().expect("a write is open");
}

/// No step where it would leave fewer pages past its ceiling to be cut off than a step moves: a hole of 1400 pages is
/// worth a step of 256 and not one of 1500.
#[test]
fn no_step_is_taken_where_it_would_leave_fewer_to_cut_than_it_moves() {
    let mut db = made();
    rows(&mut db, b"low", 200, 0x10);
    rows(&mut db, b"hole", 1400, 0x20);
    rows(&mut db, b"tail", 20, 0x30);
    dropped(&mut db, b"hole");
    assert!(db.ceiling().is_some());
    db.set_moves(1500);
    assert_eq!(db.ceiling(), None);
}

/// How many pages at or past `page` are not free.
fn used_past(db: &Db<Sim>, page: u64) -> u64 {
    let free: u64 = db.space().free().map(|(first, pages)| (first + pages).saturating_sub(first.max(page))).sum();
    db.store().end() - page - free
}

/// A step whose commit finds no room below its ceiling with nothing across it, here for a value whose pages are to lie
/// together and what is free below lies ten pages at a time, is followed by one with no more than half as many pages
/// past its ceiling; and these end, with none taken.
#[test]
fn a_step_that_finds_no_room_with_nothing_across_its_ceiling_is_followed_by_one_half_as_large() {
    let mut db = made();
    db.set_moves(64);
    // Values of ten pages, each with one of a page after it: dropped, they leave holes of ten pages.
    for nth in 0..200_u32 {
        committed(&mut db, |db| {
            assert_eq!(db.put(b"tens", &nth.to_be_bytes(), &vec![1; 10 * PAGE as usize]), Ok(false));
            assert_eq!(db.put(b"ones", &nth.to_be_bytes(), &vec![2; PAGE as usize]), Ok(false));
        });
    }
    dropped(&mut db, b"tens");
    committed(&mut db, |db| assert_eq!(db.put(b"long", b"v", &vec![3; 30 * PAGE as usize]), Ok(false)));
    let before = read(&mut db);
    let mut tried = Vec::new();
    while let Some(ceiling) = db.ceiling() {
        tried.push((ceiling, used_past(&db, ceiling)));
        db.begin().expect("no write is open");
        assert!(db.vacuum().expect("it is read") > 0);
        match db.commit() {
            Err(Error::NoRoom { .. }) => db.abort().expect("a write is open"),
            other => panic!("{tried:?}: {other:?}"),
        }
        assert!(tried.len() < 8, "{tried:?}");
    }
    assert!(tried.len() >= 2 && tried[1].1 <= tried[0].1 / 2, "{tried:?}");
    assert_eq!(read(&mut db), before);
}

/// No step where what is leased lies at or past where its ceiling would be: no step moves what is leased.
#[test]
fn no_step_is_taken_where_a_lease_reaches_the_ceiling() {
    let mut db = with_a_hole(|db| rows(db, b"tail", 200, 0x30));
    let ceiling = db.ceiling().expect("a step is to be taken");
    let (first, pages) = db.space().free().find(|(first, pages)| first + pages > ceiling).expect("free past it");
    let last = (first + pages - 1).max(ceiling);
    db.hold_out(&[(last, 1)]).expect("it is held out");
    assert_eq!(db.ceiling(), None);
    db.hold_out(&[]).expect("it is let go");
    assert_eq!(db.ceiling(), Some(ceiling));
}

/// Through a hold: rows low in the file, a large tree after them and rows after that, the large tree dropped; and a
/// tree after those dropped too, if `ended`, so that free pages end the file. Its newest commit.
fn held_with_a_hole(machine: &Machine, ended: bool) -> (Hold<Process>, Seq) {
    let mut hold = Hold::make(machine.process(), PAGE as u32, WHICH, LEAST, 1).expect("it is made");
    let rows = |hold: &mut Hold<Process>, tree: &'static [u8], rows: u32| {
        hold.transact(|db| (0..rows).try_for_each(|key| db.put(tree, &key.to_be_bytes(), &[7; 1800]).map(|_| ())))
            .expect("it is committed")
    };
    let gone = |hold: &mut Hold<Process>, tree: &'static [u8]| {
        hold.transact(|db| db.drop_tree(tree).map(|_| ())).expect("it is committed");
    };
    rows(&mut hold, b"low", 200);
    rows(&mut hold, b"hole", 1400);
    rows(&mut hold, b"tail", 200);
    gone(&mut hold, b"hole");
    if ended {
        // Longer than the hole, so that it lies past the end.
        rows(&mut hold, b"end", 2000);
        gone(&mut hold, b"end");
    }
    let mut newest = Seq::NONE;
    for _ in 0..2 {
        newest = hold.transact(|db| db.put(b"low", b"after", b"it").map(|_| ())).expect("it is committed").0;
    }
    (hold, newest)
}

/// A step a hold takes is a commit that says it maintains: a watch of what an index answers may pass it over.
#[test]
fn a_step_is_a_commit_that_maintains() {
    let machine = Machine::new();
    let (mut hold, newest) = held_with_a_hole(&machine, false);
    assert!(hold.vacuum().expect("it is taken") > 0);
    let changes = hold.changes(newest).expect("it is read").expect("the journal has them");
    assert_eq!(changes.len(), 1);
    assert!(changes[0].1.maintains());
}

/// What a step's commit says is free is what is free, past its ceiling too, where what is free is held out while it is
/// made: a process that joins after it has the pages free that the one that took it has.
#[test]
fn a_process_that_joins_after_a_step_has_the_same_pages_free() {
    let machine = Machine::new();
    let (mut hold, _) = held_with_a_hole(&machine, true);
    let ceiling = hold.tree().ceiling().expect("a step is to be taken");
    assert!(hold.tree().space().free().any(|(first, pages)| first + pages > ceiling), "free past the ceiling");
    assert!(hold.vacuum().expect("it is taken") > 0);
    let mut joined = Hold::join(machine.process(), WHICH, LEAST, 1).expect("it is laid out");
    joined.catch_up().expect("it follows");
    assert_eq!(joined.tree().space().free_and_out(), hold.tree().space().free_and_out());
    let waiting = |hold: &mut Hold<Process>| {
        let mut waiting: Vec<_> = hold.tree().space().queued().collect();
        waiting.sort_unstable();
        waiting
    };
    assert_eq!(waiting(&mut joined), waiting(&mut hold));
}

/// A checkpoint takes a step; but not in a process whose last cut the system refused, since no cut would give back what
/// it moves.
#[test]
fn a_checkpoint_takes_a_step_unless_the_last_cut_was_refused() {
    let newest = |hold: &mut Hold<Process>| {
        hold.catch_up().expect("it follows");
        hold.tree().seq(At::Newest).expect("it is there")
    };
    let machine = Machine::new();
    let (mut hold, _) = held_with_a_hole(&machine, true);
    let before = newest(&mut hold);
    hold.checkpoint().expect("it is taken");
    assert!(newest(&mut hold) > before, "a step was committed");
    let machine = Machine::new();
    let (mut hold, _) = held_with_a_hole(&machine, true);
    let before = newest(&mut hold);
    assert!(hold.tree().ceiling().is_some());
    // The data file's next call is the cut, and it is refused.
    let long = machine.bytes(Name::Data).expect("it is there").len();
    machine.refuse_after(|name| name == Name::Data, Some(0));
    hold.give_back(GIVES_BACK).expect("it gives back");
    assert!(!machine.is_to_refuse());
    assert_eq!(machine.bytes(Name::Data).expect("it is there").len(), long, "the cut was refused");
    hold.checkpoint().expect("it is taken");
    assert_eq!(newest(&mut hold), before, "no step was committed");
}

/// A checkpoint that does not wait for the writer lock, as a close's, takes no step, whether it publishes a commit or
/// has nothing newer to publish: the step is a write.
#[test]
fn a_checkpoint_that_does_not_wait_takes_no_step() {
    let machine = Machine::new();
    let (mut hold, _) = held_with_a_hole(&machine, true);
    hold.catch_up().expect("it follows");
    let before = hold.tree().seq(At::Newest).expect("it is there");
    assert!(hold.tree().ceiling().is_some());
    assert!(hold.checkpoint_unless_writing().expect("it is taken").is_some(), "it is published");
    hold.catch_up().expect("it follows");
    assert_eq!(hold.tree().seq(At::Newest).expect("it is there"), before, "no step was committed");
    assert!(hold.tree().ceiling().is_some(), "one is still to be taken");
    assert_eq!(hold.checkpoint_unless_writing(), Ok(None), "nothing is newer to publish");
    hold.catch_up().expect("it follows");
    assert_eq!(hold.tree().seq(At::Newest).expect("it is there"), before, "no step was committed");
}

/// A step published by a checkpoint that took none, with nothing written since, is taken by the next checkpoint that
/// waits: no commit is newer for it to publish, and the step is not left for a write that may never come.
#[test]
fn a_step_still_to_be_taken_is_taken_by_a_checkpoint_with_nothing_new_to_publish() {
    let machine = Machine::new();
    let (mut hold, _) = held_with_a_hole(&machine, true);
    assert!(hold.checkpoint_unless_writing().expect("it is taken").is_some(), "it is published");
    hold.catch_up().expect("it follows");
    let published = hold.tree().seq(At::Newest).expect("it is there");
    assert!(hold.tree().ceiling().is_some(), "a step is to be taken");
    assert_eq!(hold.checkpoint().expect("it is taken"), None, "nothing is newer to publish");
    hold.catch_up().expect("it follows");
    let changes = hold.changes(published).expect("it is read").expect("the journal has them");
    assert_eq!(changes.len(), 1, "one step was committed");
    assert!(changes[0].1.maintains());
}

/// Nor is it taken by one once the last cut was refused, since no cut would give back what it moves.
#[test]
fn a_step_still_to_be_taken_is_not_taken_by_a_checkpoint_with_nothing_new_once_a_cut_is_refused() {
    let machine = Machine::new();
    let (mut hold, _) = held_with_a_hole(&machine, true);
    assert!(hold.checkpoint_unless_writing().expect("it is taken").is_some(), "it is published");
    let published = newest(&mut hold);
    assert!(hold.tree().ceiling().is_some(), "a step is to be taken");
    // A lease longer than the file lies past its end; let go, it leaves free pages there, and their cut is refused.
    let lease = hold.lease(data_pages(&machine)).expect("it is leased");
    hold.end_lease(lease).expect("it ends");
    let long = data_pages(&machine);
    machine.refuse_after(|name| name == Name::Data, Some(0));
    hold.give_back(GIVES_BACK).expect("it gives back");
    assert!(!machine.is_to_refuse());
    assert_eq!(data_pages(&machine), long, "the cut was refused");
    assert_eq!(hold.checkpoint(), Ok(None));
    assert_eq!(newest(&mut hold), published, "no step was taken");
    assert!(hold.tree().ceiling().is_some());
}

/// A checkpoint with no step to take begins no write: after a recovery, whose session's epoch is begun by its first
/// write, the epoch is still to be begun and nothing more is committed.
#[test]
fn a_checkpoint_with_no_step_to_take_begins_no_write() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE as u32, WHICH, LEAST, 1).expect("it is made");
    let (last, ()) = hold
        .transact(|db| (0..200_u32).try_for_each(|key| db.put(b"t", &key.to_be_bytes(), &[7; 1800]).map(|_| ())))
        .expect("it is committed");
    assert_eq!(hold.sync(), Ok(last));
    drop(hold);
    machine.restart(0);
    let mut opened = Hold::open(machine.process(), WHICH, LEAST).expect("it is recovered");
    let pending = opened.lock_file().pending_epoch();
    assert!(pending.is_some());
    assert_eq!(opened.tree().ceiling(), None);
    assert!(opened.checkpoint().expect("it is taken").is_some(), "it is published");
    assert_eq!(opened.lock_file().committed(), last);
    assert_eq!(opened.lock_file().pending_epoch(), pending, "no write began the epoch");
}

/// The ceiling is the lowest page with no more than a step's pages past it that are not free: exactly as many lie past
/// it, and one more past the page before it.
#[test]
fn the_ceiling_has_exactly_a_step_s_pages_past_it() {
    let mut db = with_a_hole(|db| rows(db, b"tail", 120, 0x30));
    db.set_moves(64);
    let ceiling = db.ceiling().expect("a step is to be taken");
    assert_eq!((used_past(&db, ceiling), used_past(&db, ceiling - 1)), (64, 65));
}

/// No step where nothing that is not free lies past the hole: the free pages that end the file a cut gives back as
/// they are.
#[test]
fn no_step_is_taken_where_all_past_a_hole_is_free() {
    let mut db = made();
    db.set_moves(64);
    rows(&mut db, b"low", 200, 0x10);
    rows(&mut db, b"hole", 1400, 0x20);
    dropped(&mut db, b"hole");
    assert_eq!(db.ceiling(), None);
}

/// After a step, what it stopped using waits past its ceiling, in the free pages that would end the file were it free: a
/// step that moves nothing is to be taken for it. Not for a reader that holds it, nor once steps move nothing.
#[test]
fn a_step_that_moves_nothing_is_to_be_taken_for_what_waits_in_the_tail() {
    let mut db = with_a_hole(|db| rows(db, b"tail", 200, 0x30));
    let before = db.seq(At::Newest).expect("it is there");
    assert!(step(&mut db) > 0);
    assert!(db.tail(None, GIVES_BACK));
    assert!(!db.tail(Some(before), GIVES_BACK), "a reader of the commit before the step holds what it stopped using");
    db.set_moves(0);
    assert!(!db.tail(None, GIVES_BACK));
}

/// A step that moves nothing grows the file not at all and leaves every tree as it read; and no more than [`TAIL_STEPS`]
/// are taken one after another while the file ends where it did. Where nothing waits, none is.
#[test]
fn steps_that_move_nothing_grow_nothing_and_are_no_more_than_a_few_one_after_another() {
    let mut db = with_a_hole(|db| rows(db, b"tail", 200, 0x30));
    let before = read(&mut db);
    assert!(step(&mut db) > 0);
    let end = db.store().end();
    let mut taken = 0;
    loop {
        db.begin().expect("no write is open");
        if !db.free_the_tail(None, GIVES_BACK).expect("a write is open") {
            db.abort().expect("a write is open");
            break;
        }
        db.commit().expect("it is committed");
        taken += 1;
        assert!(taken <= TAIL_STEPS, "{taken}");
    }
    assert_eq!(taken, TAIL_STEPS);
    assert_eq!(db.store().end(), end, "the file is not grown");
    assert_eq!(read(&mut db), before);
    let mut db = made();
    rows(&mut db, b"low", 200, 0x10);
    db.begin().expect("no write is open");
    assert_eq!(db.free_the_tail(None, GIVES_BACK), Ok(false));
    db.abort().expect("a write is open");
}

/// The ceiling counts no page a cut has given back: past the last page that is not free the file is cut short, and a step
/// would then leave fewer pages to be cut off than it moves.
#[test]
fn the_ceiling_counts_no_page_a_cut_has_given_back() {
    let mut db = made();
    db.set_moves(128);
    rows(&mut db, b"low", 200, 0x10);
    rows(&mut db, b"hole", 100, 0x20);
    rows(&mut db, b"tail", 20, 0x30);
    rows(&mut db, b"end", 2000, 0x40);
    committed(&mut db, |db| assert_eq!(db.drop_tree(b"end"), Ok(true)));
    dropped(&mut db, b"hole");
    assert!(db.ceiling().is_some());
    let end = db.store().end();
    let (first, _) = db.space().free().last().filter(|(first, pages)| first + pages == end).expect("free pages end it");
    db.store_mut().cut(first).expect("it is cut");
    assert_eq!(db.file_end(), first);
    assert_eq!(db.ceiling(), None);
}

/// Through a hold: rows low in the file and a tree of `rows` rows after them, dropped. Its newest commit, and how many
/// pages the data file holds.
fn held_with_a_tree_dropped_at_the_end(machine: &Machine, rows: u32) -> (Hold<Process>, Seq, u64) {
    let mut hold = Hold::make(machine.process(), PAGE as u32, WHICH, LEAST, 1).expect("it is made");
    for (tree, count) in [(&b"low"[..], 200), (&b"end"[..], rows)] {
        hold.transact(|db| (0..count).try_for_each(|key| db.put(tree, &key.to_be_bytes(), &[7; 1800]).map(|_| ())))
            .expect("it is committed");
    }
    let (newest, _) = hold.transact(|db| db.drop_tree(b"end").map(|_| ())).expect("it is committed");
    let long = machine.bytes(Name::Data).expect("it is there").len() as u64 / PAGE;
    (hold, newest, long)
}

fn newest(hold: &mut Hold<Process>) -> Seq {
    hold.catch_up().expect("it follows");
    hold.tree().seq(At::Newest).expect("it is there")
}

/// A tree dropped at the file's end is given back by checkpoints alone, with no step to take and nothing written after:
/// what it held waits for a commit after a checkpoint newer than the drop, which a checkpoint with no commit newer than the
/// newest checkpoint makes.
#[test]
fn a_tree_dropped_at_the_end_is_given_back_by_checkpoints_alone() {
    let machine = Machine::new();
    let (mut hold, dropped, long) = held_with_a_tree_dropped_at_the_end(&machine, 1000);
    assert_eq!(hold.tree().ceiling(), None);
    assert_eq!(hold.checkpoint(), Ok(Some(dropped)));
    assert_eq!(newest(&mut hold), dropped, "no step was taken");
    assert_eq!(hold.checkpoint(), Ok(None));
    assert!(newest(&mut hold) > dropped, "a step that moves nothing was taken");
    quiet(&mut hold);
    let short = machine.bytes(Name::Data).expect("it is there").len() as u64 / PAGE;
    assert!(short < long, "the file ends at page {short}, where it ended at {long}");
}

/// What a reader holds of the tail drives no commits: checkpoints walk what was dropped and then make none, and the file
/// keeps its length. Once the reader ends, they give the tail back.
#[test]
fn a_tail_a_reader_holds_is_given_back_once_it_ends() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE as u32, WHICH, LEAST, 1).expect("it is made");
    hold.transact(|db| (0..200_u32).try_for_each(|key| db.put(b"low", &key.to_be_bytes(), &[7; 1800]).map(|_| ())))
        .expect("it is committed");
    hold.transact(|db| (0..1000_u32).try_for_each(|key| db.put(b"end", &key.to_be_bytes(), &[7; 1800]).map(|_| ())))
        .expect("it is committed");
    let reader = hold.read_kept().expect("it reads");
    hold.transact(|db| db.drop_tree(b"end").map(|_| ())).expect("it is committed");
    let long = machine.bytes(Name::Data).expect("it is there").len() as u64 / PAGE;
    quiet(&mut hold);
    assert!(hold.tree().dropped().next().is_none(), "what was dropped is walked");
    assert_eq!(machine.bytes(Name::Data).expect("it is there").len() as u64 / PAGE, long);
    drop(reader);
    quiet(&mut hold);
    let short = machine.bytes(Name::Data).expect("it is there").len() as u64 / PAGE;
    assert!(short < long, "the file ends at page {short}, where it ended at {long}");
}

/// Checkpoints until three in a row leave the newest commit as it was, and no more than 100.
fn quiet(hold: &mut Hold<Process>) {
    let mut seen = vec![newest(hold)];
    while seen.len() < 4 || seen[seen.len() - 3..].iter().any(|seq| *seq != seen[seen.len() - 1]) {
        assert!(seen.len() < 100, "commits are still made: {seen:?}");
        hold.checkpoint().expect("it is taken");
        seen.push(newest(hold));
    }
}

/// Checkpoints alone, with nothing written, take every step there is and give the tail back: what the last steps stopped
/// using waits for a commit after a checkpoint newer than theirs, which a checkpoint whose step moves nothing makes, or one
/// with no commit newer than the newest checkpoint. Then they make none.
#[test]
fn checkpoints_alone_take_every_step_and_give_back_the_tail_and_then_make_no_commit() {
    let machine = Machine::new();
    let (mut hold, _) = held_with_a_hole(&machine, false);
    hold.tree().set_moves(32);
    let long = machine.bytes(Name::Data).expect("it is there").len() as u64 / PAGE;
    quiet(&mut hold);
    assert_eq!(hold.tree().ceiling(), None);
    let short = machine.bytes(Name::Data).expect("it is there").len() as u64 / PAGE;
    assert!(short < long, "the file ends at page {short}, where it ended at {long}");
}

/// The steps that free the tail, those that walk what was dropped among them, each say they maintain and change no key
/// and no name: a read of every tree and every name, made before them, meets none of them.
#[test]
fn steps_that_move_nothing_meet_no_read() {
    let machine = Machine::new();
    let (mut hold, dropped, _) = held_with_a_tree_dropped_at_the_end(&machine, 300);
    quiet(&mut hold);
    let changes = hold.changes(dropped).expect("it is read").expect("the journal has them");
    assert!(!changes.is_empty(), "steps were taken");
    let mut read = Ranges::new();
    let all = (Bound::Unbounded, Bound::Unbounded);
    for tree in [&b"low"[..], b"end"] {
        read.range(tree, all.clone());
    }
    read.names(all);
    for (seq, ranges) in &changes {
        assert!(ranges.maintains(), "{seq:?} maintains");
        assert!(!read.meets(ranges) && !ranges.meets(&read), "{seq:?} meets no read");
    }
}

fn data_pages(machine: &Machine) -> u64 {
    machine.bytes(Name::Data).expect("it is there").len() as u64 / PAGE
}

/// A subtree dropped whole and yet to be walked has a step that moves nothing taken for it, whatever lies in the tail,
/// since each walks some of it; but not once a read of one has been put off, which the next could put off again.
#[test]
fn a_step_that_moves_nothing_is_to_be_taken_while_what_was_dropped_is_yet_to_be_walked() {
    let mut db = made();
    committed(&mut db, |db| {
        for n in 0..30_000 {
            db.put(b"big", format!("row/{n:08}").as_bytes(), &[n as u8; 200]).expect("it is put");
        }
    });
    committed(&mut db, |db| assert_eq!(db.drop_tree(b"big"), Ok(true)));
    assert!(db.dropped().next().is_some());
    assert!(db.tail(None, u64::MAX));
    db.begin().expect("no write is open");
    db.store_mut().file_mut().refuse_next(hardwood_sim::Call::CopyOut);
    db.commit().expect("it is committed");
    assert_eq!(db.put_off(), 1);
    assert!(db.dropped().next().is_some());
    assert!(!db.tail(None, u64::MAX));
}

/// A tree dropped whole, too large for a commit to walk at once, is walked and given back by checkpoints alone.
#[test]
fn a_large_tree_dropped_is_walked_and_given_back_by_checkpoints_alone() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE as u32, WHICH, LEAST, 1).expect("it is made");
    hold.transact(|db| (0..200_u32).try_for_each(|key| db.put(b"low", &key.to_be_bytes(), &[7; 1800]).map(|_| ())))
        .expect("it is committed");
    hold.transact(|db| {
        (0..30_000_u32).try_for_each(|n| db.put(b"big", format!("row/{n:08}").as_bytes(), &[n as u8; 200]).map(|_| ()))
    })
    .expect("it is committed");
    hold.transact(|db| db.drop_tree(b"big").map(|_| ())).expect("it is committed");
    assert!(hold.tree().dropped().next().is_some());
    let long = data_pages(&machine);
    quiet(&mut hold);
    assert!(hold.tree().dropped().next().is_none(), "what was dropped is walked");
    let short = data_pages(&machine);
    assert!(short < long / 4, "the file ends at page {short}, where it ended at {long}");
}

/// A process whose last cut was refused takes no step that moves nothing either: no cut would give back what it frees.
#[test]
fn no_step_that_moves_nothing_is_taken_once_a_cut_is_refused() {
    let machine = Machine::new();
    let (mut hold, dropped, _) = held_with_a_tree_dropped_at_the_end(&machine, 1000);
    assert_eq!(hold.checkpoint(), Ok(Some(dropped)));
    // A lease let go past the end leaves free pages there, and their cut is refused.
    let lease = hold.lease(2 * GIVES_BACK).expect("it is leased");
    hold.end_lease(lease).expect("it ends");
    let long = data_pages(&machine);
    machine.refuse_after(|name| name == Name::Data, Some(0));
    hold.give_back(GIVES_BACK).expect("it gives back");
    assert!(!machine.is_to_refuse());
    assert_eq!(data_pages(&machine), long, "the cut was refused");
    assert_eq!(hold.checkpoint(), Ok(None));
    assert_eq!(newest(&mut hold), dropped, "no step was taken");
}

/// Where the newest commit's space record lies past free pages that end the file, nothing else in the way, a step that
/// moves nothing writes it again below them, and the cut gives them back: here a lease let go, the record grown past it.
#[test]
fn a_space_record_past_free_pages_at_the_end_is_written_again_below_them() {
    let machine = Machine::new();
    let mut hold = Hold::make(machine.process(), PAGE as u32, WHICH, LEAST, 1).expect("it is made");
    // Values in pages of their own, and rows after them that stay.
    hold.transact(|db| (0..600_u32).try_for_each(|key| db.put(b"vals", &key.to_be_bytes(), &[3; 5000]).map(|_| ())))
        .expect("it is committed");
    hold.transact(|db| (0..20_u32).try_for_each(|key| db.put(b"keep", &key.to_be_bytes(), &[7; 1800]).map(|_| ())))
        .expect("it is committed");
    let lease = hold.lease(2 * GIVES_BACK).expect("it is leased");
    // Every value taken away: the record that says so is longer than any free extent, and lies past the lease.
    hold.transact(|db| db.drop_tree(b"vals").map(|_| ())).expect("it is committed");
    for _ in 0..2 {
        hold.transact(|db| db.put(b"keep", b"after", b"it").map(|_| ())).expect("it is committed");
    }
    hold.end_lease(lease).expect("it ends");
    let long = data_pages(&machine);
    quiet(&mut hold);
    let short = data_pages(&machine);
    assert!(short + GIVES_BACK <= long, "the file ends at page {short}, where it ended at {long}");
}

/// Rows low in the file, `pad` rows after them dropped, and a value of `long` pages at the end, longer than they held,
/// taken away and freed: the space record before it lying just below, and the newest below that. What waits, as its
/// first page and how many, with nothing but free pages past it.
fn waits_first_in_the_tail(pad: u32, long: usize) -> (Db<Sim>, u64, u64) {
    let mut db = made();
    rows(&mut db, b"low", 200, 0x10);
    rows(&mut db, b"pad", pad, 0x20);
    rows(&mut db, b"mid", 20, 0x30);
    dropped(&mut db, b"pad");
    for _ in 0..4 {
        committed(&mut db, |_| {});
    }
    committed(&mut db, |db| assert_eq!(db.put(b"v", b"long", &vec![5; long * PAGE as usize]), Ok(false)));
    committed(&mut db, |db| assert_eq!(db.delete(b"v", b"long"), Ok(true)));
    committed(&mut db, |_| {});
    let end = db.store().end();
    let waits: Vec<_> = db.space().queued().map(|(_, extent)| extent).collect();
    let [(first, pages)] = waits[..] else { panic!("one extent waits: {waits:?}") };
    assert_eq!(
        db.space().free().last(),
        Some((first + pages, end - first - pages)),
        "it is followed by free pages alone"
    );
    let said = db.space_of(At::Newest).expect("it is read").expect("it is said").page.get();
    assert!(said < first, "the newest says the space below it: {said} against {first}");
    (db, first, pages)
}

/// What waits with nothing but free pages past it is the tail's first.
#[test]
fn what_waits_first_in_the_tail_has_a_step_that_moves_nothing_taken_for_it() {
    let (db, _, _) = waits_first_in_the_tail(200, 300);
    assert!(db.tail(None, GIVES_BACK));
}

/// How many pages run down from `end` that are free, wait, or hold what the newest commit says of the space (which the
/// next writes again): the most a step that moves nothing gives back, with no snapshot held.
fn given_back_below(db: &Db<Sim>, end: u64) -> u64 {
    let said =
        db.space_of(At::Newest).expect("it is read").map(|said| (said.page.get(), said.len.div_ceil(PAGE as u64)));
    let extents: Vec<_> = db.space().free().chain(db.space().queued().map(|(_, extent)| extent)).chain(said).collect();
    let back = |page: u64| extents.iter().any(|&(at, n)| (at..at + n).contains(&page));
    (0..end).rev().take_while(|&page| back(page)).count() as u64
}

/// What waits, once the file is cut short where the free pages after it begin: the tail runs down from where the file
/// ends, and no more is counted, since what was cut off is given back already. A step that moves nothing is to be
/// taken for as many pages as that run, and not for one more.
#[test]
fn what_a_cut_gave_back_is_no_part_of_the_tail() {
    let (mut db, first, pages) = waits_first_in_the_tail(200, 300);
    db.store_mut().cut(first + pages).expect("it is cut");
    assert_eq!(db.file_end(), first + pages);
    assert_eq!(db.ceiling(), None);
    let run = given_back_below(&db, first + pages);
    assert!(run >= pages && run < pages + 300, "what waits, and what lies free below it, and nothing cut off: {run}");
    assert!(db.tail(None, run), "{run} pages wait at the file's end, or lie free below what does");
    assert!(!db.tail(None, run + 1), "what was cut off is not counted");
}

/// A step that moves nothing, in a file cut short, puts its commit's pages below where the file ends, and its commit is
/// refused where nothing free lies there, though free pages lie past it that the cut gave back.
#[test]
fn a_step_that_moves_nothing_takes_no_page_a_cut_gave_back() {
    // Enough free below for a page apiece to take more than a page to say.
    let (mut db, first, pages) = waits_first_in_the_tail(400, 600);
    db.store_mut().cut(first + pages).expect("it is cut");
    // Nothing below where the file ends to be given out but what waits, the space record before the newest, which the
    // step frees: what is free there held out a page at a time, so that what the step's commit says of the space takes
    // more pages than wait.
    assert_eq!(pages, 1);
    let below: Vec<_> = db.space().free().filter(|(at, _)| *at < first).flat_map(|(at, n)| at..at + n).collect();
    assert!(below.len() > 4096 / 16, "{} pages", below.len());
    db.hold_out(&below.iter().map(|page| (*page, 1)).collect::<Vec<_>>()).expect("no write is open");
    assert!(db.space().free().all(|(at, _)| at >= first + pages), "{:?}", db.space().free().collect::<Vec<_>>());
    let before = read(&mut db);
    db.begin().expect("no write is open");
    assert_eq!(db.free_the_tail(None, pages), Ok(true));
    let made = db.commit();
    assert!(matches!(made, Err(Error::NoRoom { .. })), "{made:?}");
    db.abort().expect("a write is open");
    assert_eq!(db.store().room(), first + pages, "the file is not grown");
    assert_eq!(read(&mut db), before);
}

/// Where the file ends, where the newest commit's space record lies, and where what waits does.
type End = (u64, Option<(u64, u64)>, Vec<(u64, u64)>);

/// The pages that end the file, as the newest commit's space record and what waits lie: the first page of each, and how
/// many.
fn the_end(db: &Db<Sim>) -> End {
    let said = db.space_of(At::Newest).expect("it is read").map(|said| (said.page.get(), said.len.div_ceil(PAGE)));
    (db.store().end(), said, db.space().queued().map(|(_, extent)| extent).collect())
}

/// Where the newest commit's space record ends the file, and all that waits lies below it, the record is the tail: the
/// next commit writes it again and it then waits, so a step that moves nothing is to be taken for it.
#[test]
fn the_newest_space_record_at_the_end_is_the_tail() {
    let mut db = made();
    rows(&mut db, b"low", 200, 0x10);
    committed(&mut db, |db| assert_eq!(db.put(b"low", b"more", b"it"), Ok(false)));
    let (end, said, waits) = the_end(&db);
    let (at, pages) = said.expect("it is said");
    assert_eq!(at + pages, end, "the record ends the file");
    assert!(!waits.is_empty() && waits.iter().all(|(first, pages)| first + pages <= at), "{waits:?} below {at}");
    assert!(db.space().free().all(|(first, pages)| first + pages <= at));
    assert!(db.tail(None, pages));
}

/// Where what the newest commit keeps ends the file, here a long value, nothing is in the tail, though pages wait and
/// free pages lie with them below it: no step that moves nothing is to be taken.
#[test]
fn where_what_is_kept_ends_the_file_nothing_is_in_the_tail() {
    let mut db = made();
    rows(&mut db, b"low", 200, 0x10);
    committed(&mut db, |db| assert_eq!(db.put(b"low", b"more", b"it"), Ok(false)));
    committed(&mut db, |db| assert_eq!(db.put(b"v", b"long", &vec![5; 50 * PAGE as usize]), Ok(false)));
    let (end, said, waits) = the_end(&db);
    let below = |(first, pages): &(u64, u64)| first + pages <= end - 50;
    assert!(said.iter().all(below) && !waits.is_empty() && waits.iter().all(below), "{said:?} {waits:?}");
    assert!(db.space().free().next().is_some() && db.space().free().all(|extent| below(&extent)));
    assert!(!db.tail(None, 1));
}

/// Take steps that move nothing, each in a commit of its own, while `more` says to and one is to be taken: how many.
fn steps_that_move_nothing(db: &mut Db<Sim>, more: impl Fn(&Db<Sim>) -> bool) -> usize {
    let mut taken = 0;
    while more(db) {
        db.begin().expect("no write is open");
        if !db.free_the_tail(None, GIVES_BACK).expect("a write is open") {
            db.abort().expect("a write is open");
            break;
        }
        db.commit().expect("it is committed");
        taken += 1;
        assert!(taken < 1000, "steps are still taken");
    }
    taken
}

/// Steps that walk what was dropped are not counted among those taken one after another: after more of them than
/// [`TAIL_STEPS`], as many as that are still taken for what then waits in the tail.
#[test]
fn steps_that_walk_what_was_dropped_are_not_counted() {
    let mut db = made();
    rows(&mut db, b"low", 200, 0x10);
    committed(&mut db, |db| {
        for n in 0..30_000 {
            db.put(b"big", format!("row/{n:08}").as_bytes(), &[n as u8; 200]).expect("it is put");
        }
    });
    committed(&mut db, |db| assert_eq!(db.drop_tree(b"big"), Ok(true)));
    let walks = steps_that_move_nothing(&mut db, |db| db.dropped().next().is_some());
    assert!(db.dropped().next().is_none(), "what was dropped is walked");
    assert!(walks > usize::from(TAIL_STEPS), "{walks}");
    assert_eq!(steps_that_move_nothing(&mut db, |_| true), usize::from(TAIL_STEPS));
}

/// What a step that moves nothing frees, taken by a checkpoint with nothing newer to publish, that checkpoint gives back:
/// the first checkpoint that leaves the file shorter is one that took such a step, and not the one after, which publishes
/// it.
#[test]
fn a_checkpoint_gives_back_what_the_step_it_took_freed() {
    let machine = Machine::new();
    let (mut hold, _, long) = held_with_a_tree_dropped_at_the_end(&machine, 300);
    for _ in 0..20 {
        let before = newest(&mut hold);
        let published = hold.checkpoint().expect("it is taken");
        if data_pages(&machine) < long {
            assert_eq!(published, None, "nothing newer was published");
            assert!(newest(&mut hold) > before, "a step was taken");
            return;
        }
    }
    panic!("the file still ends at page {}", data_pages(&machine));
}

/// Pages of the newest commit's space record at or past `ceiling`.
fn record_past<F: File>(db: &Db<F>, ceiling: u64) -> u64 {
    let said = db.space_of(At::Newest).expect("it is read");
    said.map_or(0, |said| {
        let (first, pages) = (said.page.get(), said.len.div_ceil(PAGE));
        (first + pages).saturating_sub(first.max(ceiling))
    })
}

/// Hold out every free page at or past the ceiling, so that what is written lies below it.
fn hold_out_past_the_ceiling<F: File>(db: &mut Db<F>) {
    let ceiling = db.ceiling().expect("a step is to be taken");
    let past: Vec<(u64, u64)> = db
        .space()
        .free()
        .filter(|(first, pages)| first + pages > ceiling)
        .map(|(first, pages)| (first.max(ceiling), first + pages - first.max(ceiling)))
        .collect();
    db.hold_out(&past).expect("it is held out");
}

/// Commit `write` with every free page at or past the ceiling held out, so that what it writes lies below it.
fn below_the_ceiling<F: File>(db: &mut Db<F>, write: impl FnOnce(&mut Db<F>)) {
    hold_out_past_the_ceiling(db);
    committed(db, write);
    db.hold_out(&[]).expect("it is let go");
}

/// Take a step, and say how many pages it moved and how many the newest commit kept past its ceiling before it, its
/// space record aside: what a step reads to be written again.
fn moved_and_kept(db: &mut Db<Sim>) -> (u64, u64) {
    let ceiling = db.ceiling().expect("a step is to be taken");
    let kept = kept_past(db, ceiling).len() as u64 - record_past(db, ceiling);
    (step(db), kept)
}

/// Where every page that leads to what lies past the ceiling lies past it too, a step moves exactly what is kept there:
/// each page of a tree, and the catalog's root.
#[test]
fn a_step_moves_each_page_kept_past_its_ceiling() {
    let mut db = with_a_hole(|db| rows(db, b"tail", 200, 0x30));
    let (moved, kept) = moved_and_kept(&mut db);
    assert_eq!(moved, kept);
}

/// In a process that follows another's commits, which knows nothing of how far the catalog's root reaches, a step
/// counts that root only if it lies past the ceiling, as the process that made it does: whether it does or not.
#[test]
fn a_step_counts_the_catalog_s_root_in_a_process_that_follows_as_where_it_was_made() {
    for below in [false, true] {
        let machine = Machine::new();
        let (mut one, mut other) = (machine.process(), machine.process());
        let mut made = Db::create(one.data().expect("it is made"), PAGE as u32, WHICH).expect("it takes a database");
        rows(&mut made, b"low", 200, 0x10);
        rows(&mut made, b"hole", 1400, 0x20);
        rows(&mut made, b"tail", 200, 0x30);
        dropped(&mut made, b"hole");
        if below {
            below_the_ceiling(&mut made, |db| assert_eq!(db.put(b"low", b"more", b"it"), Ok(false)));
        }
        let mut db = Db::open(other.data().expect("it is there")).expect("it is a database");
        let root = made.root(At::Newest).expect("it is there").expect("there is one");
        let space = made.space_of(At::Newest).expect("it is there");
        let seq = made.seq(At::Newest).expect("it is there");
        db.follow(seq, Some((root.child, root.height)), space).expect("what was committed is there");
        let ceiling = db.ceiling().expect("a step is to be taken");
        assert_eq!(root.child.page.get() >= ceiling, !below, "{} {ceiling}", root.child.page.get());
        let kept = kept_past(&db, ceiling).len() as u64 - record_past(&db, ceiling);
        db.begin().expect("no write is open");
        assert_eq!(db.vacuum(), Ok(kept));
        db.abort().expect("a write is open");
    }
}

/// A tree's root that lies below the ceiling, over pages that lie past it, is written again with them, and counted: a
/// root over leaves, of which one was written again below the ceiling.
#[test]
fn a_step_counts_a_root_below_its_ceiling_over_what_lies_past_it() {
    let mut db = with_a_hole(|db| rows(db, b"tail", 60, 0x30));
    below_the_ceiling(&mut db, |db| assert_eq!(db.put(b"tail", b"more", b"it"), Ok(false)));
    let (moved, kept) = moved_and_kept(&mut db);
    assert_eq!(moved, kept + 1);
}

/// A value with a head that lies wholly past the ceiling is moved with its head, its runs and its last page, which is
/// not full.
#[test]
fn a_step_moves_a_value_with_a_head_whole_past_its_ceiling() {
    let mut db = made();
    rows(&mut db, b"low", 200, 0x10);
    rows(&mut db, b"hole", 1400, 0x20);
    for nth in 0..3_u8 {
        committed(&mut db, |db| assert!(db.append(b"grown", b"g", &vec![nth; 20 * PAGE as usize + 100]).is_ok()));
    }
    dropped(&mut db, b"hole");
    let before = read(&mut db);
    let (moved, kept) = moved_and_kept(&mut db);
    assert_eq!(moved, kept);
    assert_eq!(read(&mut db), before);
}

/// How many free pages lie below `page`.
fn free_below(db: &Db<Sim>, page: u64) -> u64 {
    db.space().free().map(|(first, pages)| (first + pages).min(page).saturating_sub(first)).sum()
}

/// Where what is free below binds the ceiling, there are exactly twice as many free pages below it as there are not free
/// past it.
#[test]
fn the_ceiling_has_exactly_twice_as_many_free_below_it_as_it_moves() {
    let mut db = made();
    db.set_moves(64);
    rows(&mut db, b"low", 200, 0x10);
    rows(&mut db, b"hole", 300, 0x20);
    rows(&mut db, b"tail", 30, 0x30);
    dropped(&mut db, b"hole");
    let ceiling = db.ceiling().expect("a step is to be taken");
    let used = used_past(&db, ceiling);
    assert!(used < 64, "{used}");
    assert_eq!(free_below(&db, ceiling), 2 * used);
}

/// What is leased that ends where the ceiling would be does not reach it: a step is taken.
#[test]
fn a_lease_that_ends_at_the_ceiling_does_not_reach_it() {
    let mut db = with_a_hole(|db| rows(db, b"tail", 200, 0x30));
    let (first, pages) = db.space().free().max_by_key(|(_, pages)| *pages).expect("the hole");
    let end = first + pages;
    db.hold_out(&[(end - 10, 10)]).expect("it is held out");
    db.set_moves(used_past(&db, end));
    assert_eq!(db.ceiling(), Some(end));
}

/// What is free below lies ten pages at a time, or not much more, and `write` writes a value of [`LONG`] pages after
/// `ready`, and more is written after that: the first page of the value, which is the only run of as many pages one
/// after another that `write` wrote. Free pages end the file.
fn long_among_tens(ready: impl FnOnce(&mut Db<Sim>), write: impl FnOnce(&mut Db<Sim>)) -> (Db<Sim>, u64) {
    let mut db = made();
    for nth in 0..200_u32 {
        committed(&mut db, |db| {
            assert_eq!(db.put(b"tens", &nth.to_be_bytes(), &vec![1; 10 * PAGE as usize]), Ok(false));
            assert_eq!(db.put(b"ones", &nth.to_be_bytes(), &vec![2; PAGE as usize]), Ok(false));
        });
    }
    ready(&mut db);
    let before = kept_past(&db, 0);
    write(&mut db);
    let mut runs: Vec<(u64, u64)> = Vec::new();
    for page in kept_past(&db, 0).into_iter().filter(|page| !before.contains(page)) {
        match runs.last_mut() {
            Some((first, pages)) if *first + *pages == page => *pages += 1,
            _ => runs.push((page, 1)),
        }
    }
    let long: Vec<(u64, u64)> = runs.iter().copied().filter(|(_, pages)| *pages >= LONG).collect();
    assert!(matches!(long[..], [(_, LONG)]), "{runs:?}");
    rows(&mut db, b"after", 60, 0x30);
    rows(&mut db, b"end", 400, 0x50);
    dropped(&mut db, b"end");
    dropped(&mut db, b"tens");
    (db, long[0].0)
}

/// How many pages the value [`long_among_tens`] finds is: more than what is free below holds in one run.
const LONG: u64 = 40;

/// A step whose ceiling is the first page of what is moved whole, which then finds no room, is followed by one with no
/// more than half as many pages past it, and not by one past what it moved: nothing lay across its ceiling.
fn no_room_at_the_first_page_of(mut db: Db<Sim>, first: u64) {
    let used = used_past(&db, first);
    assert!(used > 2 * LONG, "past the value is more than half of what is past its first page: {used}");
    db.set_moves(used);
    assert_eq!(db.ceiling(), Some(first));
    db.begin().expect("no write is open");
    assert!(db.vacuum().expect("it is read") >= LONG);
    assert!(matches!(db.commit(), Err(Error::NoRoom { .. })));
    db.abort().expect("a write is open");
    let next = db.ceiling().expect("a step is to be taken");
    assert!(next > first && used_past(&db, next) <= used / 2, "{first}: {used}, then {next}: {}", used_past(&db, next));
}

/// A value in pages of its own whose first page is the ceiling lies past it, not across it.
#[test]
fn a_value_that_begins_at_the_ceiling_does_not_lie_across_it() {
    let (db, first) = long_among_tens(
        |_| {},
        |db| committed(db, |db| assert_eq!(db.put(b"long", b"v", &vec![3; (LONG * PAGE) as usize]), Ok(false))),
    );
    no_room_at_the_first_page_of(db, first);
}

/// A run of a value with a head whose first page is the ceiling lies past it, not across it.
#[test]
fn a_run_that_begins_at_the_ceiling_does_not_lie_across_it() {
    let (db, first) = long_among_tens(
        |db| committed(db, |db| assert!(db.append(b"grown", b"g", &vec![3; 10 * PAGE as usize]).is_ok())),
        |db| committed(db, |db| assert!(db.append(b"grown", b"g", &vec![4; (LONG * PAGE) as usize]).is_ok())),
    );
    no_room_at_the_first_page_of(db, first);
}

/// A run of a value with a head longer than what is copied at a time, and not a whole number of those, that lies across
/// the ceiling is moved whole, and reads as it did.
#[test]
fn a_run_longer_than_a_copy_is_moved_whole_and_reads_as_it_did() {
    let long: Vec<u8> = (0..300 * PAGE as usize + 100).map(|at| (at / PAGE as usize * 31 + at) as u8).collect();
    let mut db = made();
    rows(&mut db, b"low", 200, 0x10);
    rows(&mut db, b"hole", 1400, 0x20);
    committed(&mut db, |db| assert!(db.append(b"grown", b"g", &[7; 100]).is_ok()));
    committed(&mut db, |db| assert!(db.append(b"grown", b"g", &long).is_ok()));
    dropped(&mut db, b"hole");
    let before = read(&mut db);
    let ceiling = db.ceiling().expect("a step is to be taken");
    assert!(step(&mut db) > 300);
    assert_eq!(kept_past(&db, ceiling), Vec::<u64>::new());
    assert_eq!(read(&mut db), before);
}
